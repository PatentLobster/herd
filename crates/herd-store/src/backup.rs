//! Backups, restore, and the event log as JSON lines.
//!
//! A process which opens and closes any other
//! descriptor on the database file, its `-wal` or its `-shm` can silently
//! lose its lock and then commits. So nothing in this crate opens those
//! files except the engine, and every function here that is handed a path
//! refuses one that belongs to a database this process holds open
//! (`refuse_live_file`). A backup is made by the engine (the online backup
//! API) into a temporary file next to the destination, verified there, and
//! only then given its final name.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::engine::{Conn, Durability};
use crate::error::{Error, Result};
use crate::inject::{Entropy, OsEntropy};
use crate::lock::{self, LockFile};
use crate::model::*;
use crate::schema::{self, Counts};
use crate::view::View;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Temporary files this process is writing right now. The sweep of stale
/// ones leaves them alone.
static IN_FLIGHT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn in_flight() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a finished backup is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupReport {
    pub path: PathBuf,
    /// Size of the copy as the engine reports it.
    pub bytes: i64,
    /// The newest event in the copy, in the copy's epoch.
    pub head: Cursor,
    pub counts: Counts,
    pub copy_ms: u64,
    pub verify_ms: u64,
    /// Rules the copy breaks exactly as the store it was made from breaks
    /// them. Empty for a sound store. A copy that is page-sound and has
    /// the same problems as its source, read from the same snapshot, is a
    /// faithful copy of a damaged store; it is kept, so that a store with
    /// a broken rule can still be saved. `verify_backup` reports these
    /// problems as a failure, and `restore` takes such a file only when
    /// told to.
    pub problems: Vec<String>,
}

/// How deep a copy is checked.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Depth {
    /// The engine's own page and foreign-key checks. For a copy of an older
    /// schema version, whose rules this build may not know.
    Pages,
    /// Pages, plus the rules every committed state of this schema keeps:
    /// the copy is one transactional snapshot.
    Rules,
}

fn file_name(path: &Path) -> Result<String> {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| Error::invalid("path", path.display().to_string()))
}

fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// What marks a temporary file of this crate. The name is
/// `.<destination name>.herd-tmp-<pid>-<n>`, and the engine may leave a
/// `-journal`, `-wal` or `-shm` beside it.
const TMP_MARK: &str = ".herd-tmp-";

/// A temporary file beside the place its content is going to. Dropping it
/// removes the file and whatever the engine left beside it.
struct Temp {
    path: PathBuf,
}

impl Temp {
    fn beside(dest: &Path) -> Result<Temp> {
        let n = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let name = format!(".{}{TMP_MARK}{}-{n}", file_name(dest)?, std::process::id());
        let path = parent(dest).join(name);
        in_flight().push(path.clone());
        remove_quietly(&path);
        Ok(Temp { path })
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        remove_quietly(&self.path);
        in_flight().retain(|p| p != &self.path);
    }
}

/// Takes a file name apart: `(name of the temporary file itself, pid)` for
/// a temporary file of this crate or a file the engine left beside one.
fn temp_of(found: &str) -> Option<(&str, u32)> {
    if !found.starts_with('.') {
        return None;
    }
    let at = found.rfind(TMP_MARK)?;
    let rest = &found[at + TMP_MARK.len()..];
    let (pid, after) = rest.split_once('-')?;
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || !["", "-journal", "-wal", "-shm"].contains(&&after[digits..]) {
        return None;
    }
    let pid = pid.parse::<u32>().ok()?;
    let own = found.len() - (after.len() - digits);
    Some((&found[..own], pid))
}

/// Removes the temporary files that a killed backup, restore or export
/// left in `dir`, whatever destination they were for. Each is a full copy
/// of the database, so they must not pile up.
///
/// A file is stale when the process named in it is gone, or when it is
/// this process and the file is not one it is writing now. (If the pid was
/// given to an unrelated live process, the file stays until that process
/// ends.) Files are removed by name and never opened.
fn sweep_stale_temps(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let me = std::process::id();
    let mine: Vec<String> = in_flight()
        .iter()
        .filter_map(|p| file_name(p).ok())
        .collect();
    for entry in entries.flatten() {
        let found = entry.file_name().to_string_lossy().into_owned();
        let Some((temp, pid)) = temp_of(&found) else {
            continue;
        };
        let stale = if pid == me {
            !mine.iter().any(|t| t == temp)
        } else {
            !lock::process_exists(pid)
        };
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The files that belong to a live database and that nothing but the engine
/// may open.
pub(crate) fn engine_files(db_path: &Path) -> Vec<PathBuf> {
    let mut out = vec![db_path.to_path_buf()];
    if let Ok(name) = file_name(db_path) {
        for suffix in ["-wal", "-shm", "-journal", ".lock"] {
            out.push(db_path.with_file_name(format!("{name}{suffix}")));
        }
    }
    out
}

/// True when two paths name the same file: the same name in the same real
/// directory, or (when both exist) the same inode, whatever they are
/// called. Only looks; opens nothing.
fn same_file(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| {
        let dir = parent(p)
            .canonicalize()
            .unwrap_or_else(|_| parent(p).to_path_buf());
        dir.join(p.file_name().unwrap_or_default())
    };
    if canon(a) == canon(b) {
        return true;
    }
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => (x.dev(), x.ino()) == (y.dev(), y.ino()),
        _ => false,
    }
}

/// Refuses a path that is one of the files of a database this process
/// holds open: the database, its `-wal`, `-shm`, `-journal` or lock note,
/// under any name (a symbolic or hard link too).
///
/// Opening and closing such a file outside the engine drops the engine's
/// locks on it for the whole process. Writing an export where the engine
/// expects its rollback journal makes every later statement fail. So every
/// function of this crate that takes a path calls this before it touches
/// the path.
pub(crate) fn refuse_live_file(path: &Path, what: &'static str) -> Result<()> {
    refuse_files_of(&lock::live_databases(), path, what)
}

fn refuse_files_of<P: AsRef<Path>>(dbs: &[P], path: &Path, what: &'static str) -> Result<()> {
    for db in dbs {
        if engine_files(db.as_ref()).iter().any(|e| same_file(e, path)) {
            return Err(Error::invalid(
                what,
                format!("{} belongs to the live database", path.display()),
            ));
        }
    }
    Ok(())
}

fn remove_quietly(path: &Path) {
    let _ = std::fs::remove_file(path);
    if let Ok(name) = file_name(path) {
        for suffix in ["-journal", "-wal", "-shm"] {
            let _ = std::fs::remove_file(path.with_file_name(format!("{name}{suffix}")));
        }
    }
}

fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Renames `from` to `to` only if nothing is at `to`: the kernel checks
/// and renames in one step.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn rename_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    let a = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let b = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both pointers are NUL-terminated strings that outlive the call.
    let rc = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// As above, with `renameat2(RENAME_NOREPLACE)`. Never compiled or run by
/// the builder of this crate, who had macOS only.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn rename_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    const RENAME_NOREPLACE: libc::c_uint = 1;
    let a = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let b = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both pointers are NUL-terminated strings that outlive the call.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "linux",
    target_os = "android"
)))]
fn rename_exclusive(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "no exclusive rename on this platform",
    ))
}

/// Gives a finished temporary file its final name without ever replacing a
/// file that is already there, also when the name appears between the
/// caller's own look and this call. A hard link fails if the name exists.
/// On a file system without hard links (exFAT, some network shares) an
/// exclusive rename does the same in one step. A plain rename is never
/// used: it replaces.
fn publish(tmp: &Path, dest: &Path) -> Result<()> {
    File::open(tmp)
        .and_then(|f| f.sync_all())
        .map_err(|e| Error::io(format!("sync {}", tmp.display()), e))?;
    let exists = || Error::precondition("state", format!("{} already exists", dest.display()));
    match std::fs::hard_link(tmp, dest) {
        Ok(()) => {
            let _ = std::fs::remove_file(tmp);
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(exists()),
        Err(link) => match rename_exclusive(tmp, dest) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(exists()),
            Err(rename) => {
                return Err(Error::Io {
                    what: format!("publish {}", dest.display()),
                    message: format!("hard link: {link}; exclusive rename: {rename}"),
                })
            }
        },
    }
    sync_dir(parent(dest));
    Ok(())
}

/// What a check of a copy found, besides page damage (which is an error).
struct Checked {
    bytes: i64,
    head: Cursor,
    counts: Counts,
    profile: Option<String>,
    /// Rules of this schema the copy breaks (`Depth::Rules` only).
    rules: Vec<String>,
}

/// Opens a copy and checks it. Page damage is `Error::Verify`. Broken
/// rules come back in `rules`: the caller decides what they mean.
fn check_copy(path: &Path, depth: Depth) -> Result<Checked> {
    let copy = Conn::open_copy(path, false)?;
    let pages = copy.integrity_problems()?;
    if !pages.is_empty() {
        return Err(Error::Verify(pages));
    }
    let bytes = copy.size_bytes()?;
    let mut out = Checked {
        bytes,
        head: Cursor::new("", 0),
        counts: Counts::default(),
        profile: None,
        rules: Vec::new(),
    };
    if depth == Depth::Rules {
        out.rules = schema::snapshot_problems(&copy)?;
        // A copy of another schema version has no tables this build can
        // count; the rules above have said so.
        if copy.schema_version()? == schema::SCHEMA_VERSION {
            let epoch = schema::meta_get(&copy, schema::META_DB_EPOCH)?.unwrap_or_default();
            out.head = Cursor::new(epoch, schema::event_max_seq(&copy)?);
            out.counts = schema::counts(&copy)?;
            out.profile = schema::meta_get(&copy, schema::META_PROFILE)?;
        }
    }
    copy.close()?;
    Ok(out)
}

/// Copies the database behind `src` to `dest` and checks the copy.
///
/// With `Depth::Rules`, `src` must be inside a read transaction that has
/// already read: the copy is made from that snapshot, and when the copy
/// breaks a rule the same rules are checked on `src`, in the same
/// snapshot. The same problems on both sides mean the store is damaged and
/// the copy is faithful; any difference means the copy is torn.
fn copy_checked(
    src: &Conn,
    dest: &Path,
    forbidden: &[&Path],
    depth: Depth,
) -> Result<BackupReport> {
    refuse_files_of(forbidden, dest, "backup destination")?;
    refuse_live_file(dest, "backup destination")?;
    if dest.exists() {
        return Err(Error::precondition(
            "state",
            format!("{} already exists", dest.display()),
        ));
    }
    sweep_stale_temps(parent(dest));
    let tmp = Temp::beside(dest)?;
    let started = std::time::Instant::now();
    src.backup_to(&tmp.path)?;
    let copy_ms = started.elapsed().as_millis() as u64;
    let checked = check_copy(&tmp.path, depth)?;
    if !checked.rules.is_empty() {
        let live = schema::snapshot_problems(src)?;
        if live != checked.rules {
            return Err(Error::Verify(checked.rules));
        }
    }
    let verify_ms = started.elapsed().as_millis() as u64 - copy_ms;
    publish(&tmp.path, dest)?;
    Ok(BackupReport {
        path: dest.to_path_buf(),
        bytes: checked.bytes,
        head: checked.head,
        counts: checked.counts,
        copy_ms,
        verify_ms,
        problems: checked.rules,
    })
}

/// A verified copy for the migration runner: pages only, because the copy
/// has the old schema.
pub(crate) fn copy_verified(src: &Conn, dest: &Path, forbidden: &[&Path]) -> Result<BackupReport> {
    copy_checked(src, dest, forbidden, Depth::Pages)
}

/// A backup of a live store, from a read-only connection of its own.
pub(crate) fn backup_live(db_path: &Path, dest: &Path) -> Result<BackupReport> {
    let src = Conn::open_read(db_path)?;
    // One read transaction for the copy and for the comparison of a copy
    // that breaks a rule with its source. The first read pins the
    // snapshot; the engine's backup uses the transaction it finds open.
    let out = src.begin_read().and_then(|()| {
        schema::event_max_seq(&src)?;
        copy_checked(&src, dest, &[db_path], Depth::Rules)
    });
    src.rollback();
    let _ = src.close();
    out
}

/// Checks a backup file: it opens, the engine's integrity check is `ok`,
/// and it is one transactional snapshot (every command has its events, the
/// event log has no hole, nothing points past the newest event).
///
/// For backup files only. The files of a database this process holds open
/// are refused; use `Store::verify` for the live database. Do not point it
/// at the database of another running herdd either.
pub fn verify_backup(path: &Path) -> Result<BackupReport> {
    refuse_live_file(path, "backup")?;
    if !path.is_file() {
        return Err(Error::not_found("backup", path.display().to_string()));
    }
    let started = std::time::Instant::now();
    let checked = check_copy(path, Depth::Rules)?;
    if !checked.rules.is_empty() {
        return Err(Error::Verify(checked.rules));
    }
    Ok(BackupReport {
        path: path.to_path_buf(),
        bytes: checked.bytes,
        head: checked.head,
        counts: checked.counts,
        copy_ms: 0,
        verify_ms: started.elapsed().as_millis() as u64,
        problems: Vec::new(),
    })
}

/// How to restore. The machine id and the profile are the instance's, as
/// for `OpenOptions::new`.
#[derive(Clone)]
pub struct RestoreOptions {
    machine_id: String,
    profile: String,
    durability: Durability,
    entropy: Arc<dyn Entropy>,
    keep_replaced: bool,
    accept_rule_problems: bool,
}

impl RestoreOptions {
    pub fn new(machine_id: impl Into<String>, profile: impl Into<String>) -> RestoreOptions {
        RestoreOptions {
            machine_id: machine_id.into(),
            profile: profile.into(),
            durability: Durability::default(),
            entropy: Arc::new(OsEntropy),
            keep_replaced: true,
            accept_rule_problems: false,
        }
    }

    /// How the replaced database is synced. Give what the instance uses.
    pub fn durability(mut self, durability: Durability) -> RestoreOptions {
        self.durability = durability;
        self
    }

    /// Where the new epoch comes from.
    pub fn entropy(mut self, entropy: Arc<dyn Entropy>) -> RestoreOptions {
        self.entropy = entropy;
        self
    }

    /// Default true: before the database is replaced, a checked copy of it
    /// is written beside it (`<database file>.replaced-<epoch>-<seq>.backup`).
    /// If that copy cannot be made, nothing is replaced. With false the
    /// content that is replaced is gone; that is the way to restore over a
    /// database too damaged to copy.
    pub fn keep_replaced(mut self, keep: bool) -> RestoreOptions {
        self.keep_replaced = keep;
        self
    }

    /// Default false. With true, a backup that is page-sound but breaks a
    /// rule of the store is restored anyway: the backup of a store that
    /// was already damaged (`BackupReport::problems`).
    pub fn accept_rule_problems(mut self, accept: bool) -> RestoreOptions {
        self.accept_rule_problems = accept;
        self
    }
}

/// What a restore did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreReport {
    /// The new epoch stamped into the restored database.
    pub epoch: String,
    pub head: Cursor,
    pub counts: Counts,
    /// The copy of the database that was replaced. None when there was no
    /// database, or when keeping it was switched off.
    pub replaced: Option<PathBuf>,
    /// Rules the restored content breaks (only with
    /// `accept_rule_problems`).
    pub problems: Vec<String>,
}

/// Writes a checked copy of the database that a restore is about to
/// replace, beside it, under a name that is free.
fn keep_replaced(db_path: &Path) -> Result<PathBuf> {
    // Read-write, so the engine can recover a write-ahead log a crashed
    // herdd left; nothing is set in the file.
    let current = Conn::open_copy(db_path, true)?;
    let label = match (
        schema::meta_get(&current, schema::META_DB_EPOCH),
        schema::event_max_seq(&current),
    ) {
        (Ok(Some(epoch)), Ok(seq)) if ids::epoch(&epoch).is_ok() => format!("{epoch}-{seq}"),
        _ => "unknown".to_string(),
    };
    let name = file_name(db_path)?;
    let mut n = 1;
    let dest = loop {
        let candidate = if n == 1 {
            format!("{name}.replaced-{label}.backup")
        } else {
            format!("{name}.replaced-{label}.{n}.backup")
        };
        let candidate = db_path.with_file_name(candidate);
        if !candidate.exists() {
            break candidate;
        }
        n += 1;
    };
    // Pages only: the database may be of another schema version, and it
    // may be the damaged one the owner is replacing.
    let copied = copy_checked(&current, &dest, &[], Depth::Pages);
    let _ = current.close();
    copied.map(|_| dest)
}

/// Replaces the database at `db_path` with the content of a backup and
/// stamps a new epoch (data.md section 2). herdd must be stopped: the call
/// takes the store's lock and fails with `AlreadyOpen` otherwise.
///
/// Before anything is written:
///
/// - the backup is verified (and never written to);
/// - the backup must be of this instance's profile, or the call fails with
///   `ProfileMismatch`: a database of another profile could never be
///   opened here, and the one it replaced would be gone. A backup from
///   another machine is taken; it gets this machine's id with the new
///   epoch (data.md section 2).
///
/// Then a checked copy of the current database is written beside it
/// (`RestoreOptions::keep_replaced`), and the database is replaced through
/// the engine, in one transaction, so a crash in the middle leaves either
/// the old content or the new.
pub fn restore(backup: &Path, db_path: &Path, options: &RestoreOptions) -> Result<RestoreReport> {
    ids::machine_id(&options.machine_id)?;
    if options.profile.is_empty() {
        return Err(Error::invalid("profile", ""));
    }
    let lock = LockFile::acquire(db_path)?;
    let db_path = lock.db_path();
    refuse_live_file(backup, "backup")?;
    if !backup.is_file() {
        return Err(Error::not_found("backup", backup.display().to_string()));
    }
    let checked = check_copy(backup, Depth::Rules)?;
    if !checked.rules.is_empty() && !options.accept_rule_problems {
        return Err(Error::Verify(checked.rules));
    }
    match &checked.profile {
        Some(p) if *p == options.profile => {}
        Some(p) => {
            return Err(Error::ProfileMismatch {
                stored: p.clone(),
                given: options.profile.clone(),
            })
        }
        None => {
            return Err(Error::Verify(vec![
                "the backup names no profile: not a herd database".into(),
            ]))
        }
    }

    // Work on a private copy, so the backup file stays as it is.
    sweep_stale_temps(parent(db_path));
    let tmp = Temp::beside(db_path)?;
    let src = Conn::open_copy(backup, false)?;
    src.backup_to(&tmp.path)?;
    src.close()?;

    let mut r = [0u8; 4];
    options.entropy.fill(&mut r);
    let epoch = ids::hex8(r);
    let staged = Conn::open_copy(&tmp.path, true)?;
    staged.begin_write()?;
    schema::meta_set(&staged, schema::META_DB_EPOCH, &epoch)?;
    schema::meta_set(&staged, schema::META_MACHINE_ID, &options.machine_id)?;
    staged.commit()?;
    let head = Cursor::new(&epoch, schema::event_max_seq(&staged)?);
    let counts = schema::counts(&staged)?;
    staged.close()?;

    let has_content = std::fs::metadata(db_path).is_ok_and(|m| m.len() > 0);
    let replaced = if options.keep_replaced && has_content {
        Some(keep_replaced(db_path).map_err(|e| Error::Io {
            what: format!("keep a copy of {}", db_path.display()),
            message: format!(
                "{e}. Nothing was replaced. To replace the database without keeping it, \
                 restore with keep_replaced(false)"
            ),
        })?)
    } else {
        None
    };

    let mut live = Conn::open_write(db_path, options.durability).map_err(|e| Error::Io {
        what: format!("open {} to replace its content", db_path.display()),
        message: format!(
            "{e}. Nothing was replaced. A file the engine cannot open is not replaced by a \
             restore: move it away and restore again"
        ),
    })?;
    live.restore_from(&tmp.path)?;
    live.checkpoint()?;
    let problems = live.integrity_problems()?;
    live.close()?;
    if !problems.is_empty() {
        return Err(Error::Verify(problems));
    }
    Ok(RestoreReport {
        epoch,
        head,
        counts,
        replaced,
        problems: checked.rules,
    })
}

// ------------------------------------------------------------ event log export

/// One line of an export: the event row as stored. `payload` is the stored
/// JSON text, byte for byte.
#[derive(Serialize)]
struct LineOut<'a> {
    seq: i64,
    machine_id: &'a str,
    epoch: &'a str,
    ts: Ms,
    kind: &'a str,
    actor_kind: &'a str,
    actor_id: &'a str,
    channel: &'a str,
    cause: Option<&'a str>,
    plan_id: Option<&'a str>,
    item_id: Option<&'a str>,
    session_id: Option<&'a str>,
    payload: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LineIn {
    seq: i64,
    machine_id: String,
    epoch: String,
    ts: Ms,
    kind: String,
    actor_kind: String,
    actor_id: String,
    channel: String,
    cause: Option<String>,
    plan_id: Option<String>,
    item_id: Option<String>,
    session_id: Option<String>,
    payload: Box<RawValue>,
}

impl LineIn {
    fn into_event(self) -> Event {
        Event {
            seq: self.seq,
            machine_id: self.machine_id,
            epoch: self.epoch,
            ts: self.ts,
            kind: self.kind,
            actor_kind: self.actor_kind,
            actor_id: self.actor_id,
            channel: self.channel,
            cause: self.cause,
            plan_id: self.plan_id,
            item_id: self.item_id,
            session_id: self.session_id,
            payload: Json::stored(self.payload.get().to_string()),
        }
    }
}

/// What an export wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportReport {
    pub path: PathBuf,
    pub events: u64,
    pub first_seq: Option<i64>,
    pub last_seq: Option<i64>,
    /// The head of the log at the snapshot the export was read from.
    pub head: Cursor,
}

/// Writes the event log after `since` to `dest` as JSON lines, one event
/// per line, from one snapshot. The file appears under its name only when
/// it is complete; an existing file is never replaced.
pub(crate) fn export_events(view: &View<'_>, dest: &Path, since: &Since) -> Result<ExportReport> {
    refuse_live_file(dest, "export destination")?;
    if dest.exists() {
        return Err(Error::precondition(
            "state",
            format!("{} already exists", dest.display()),
        ));
    }
    let head = view.head()?;
    let mut at = match since {
        Since::Zero => 0,
        Since::Head => head.seq,
        Since::Cursor(c) => view.check_cursor(c)?,
    };
    sweep_stale_temps(parent(dest));
    let tmp = Temp::beside(dest)?;
    let tmp = tmp.path.as_path();
    {
        let io = |e| Error::io(format!("write {}", tmp.display()), e);
        let mut out = BufWriter::new(File::create(tmp).map_err(io)?);
        let mut report = ExportReport {
            path: dest.to_path_buf(),
            events: 0,
            first_seq: None,
            last_seq: None,
            head: head.clone(),
        };
        loop {
            let rows = schema::events_after(view.conn, at, 1000)?;
            if rows.is_empty() {
                break;
            }
            for e in rows {
                at = e.seq;
                let payload =
                    RawValue::from_string(e.payload.as_str().to_string()).map_err(|err| {
                        Error::Verify(vec![format!("event {}: payload is not JSON: {err}", e.seq)])
                    })?;
                let line = LineOut {
                    seq: e.seq,
                    machine_id: &e.machine_id,
                    epoch: &e.epoch,
                    ts: e.ts,
                    kind: &e.kind,
                    actor_kind: &e.actor_kind,
                    actor_id: &e.actor_id,
                    channel: &e.channel,
                    cause: e.cause.as_deref(),
                    plan_id: e.plan_id.as_deref(),
                    item_id: e.item_id.as_deref(),
                    session_id: e.session_id.as_deref(),
                    payload: &payload,
                };
                serde_json::to_writer(&mut out, &line).map_err(|err| Error::Io {
                    what: format!("write {}", tmp.display()),
                    message: err.to_string(),
                })?;
                out.write_all(b"\n").map_err(io)?;
                report.events += 1;
                report.first_seq.get_or_insert(e.seq);
                report.last_seq = Some(e.seq);
            }
        }
        out.flush().map_err(io)?;
        drop(out);
        publish(tmp, dest)?;
        Ok(report)
    }
}

/// What a file of exported events holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportCheck {
    pub events: u64,
    pub first_seq: Option<i64>,
    pub last_seq: Option<i64>,
    /// Every epoch seen, in order of first appearance.
    pub epochs: Vec<String>,
    pub machines: Vec<String>,
}

fn read_export(
    path: &Path,
    mut each: impl FnMut(Event) -> Result<()>,
) -> Result<(ExportCheck, Vec<String>)> {
    // Never a file of a live database: opening and closing one here would
    // drop the engine's locks on it.
    refuse_live_file(path, "export file")?;
    let file = File::open(path).map_err(|e| Error::io(format!("open {}", path.display()), e))?;
    let mut check = ExportCheck::default();
    let mut problems = Vec::new();
    let mut prev: Option<(i64, Ms)> = None;
    for (n, line) in BufReader::new(file).lines().enumerate() {
        let n = n + 1;
        if problems.len() >= 20 {
            problems.push("more problems follow; stopped after 20".into());
            break;
        }
        let line = line.map_err(|e| Error::io(format!("read {}", path.display()), e))?;
        if line.is_empty() {
            problems.push(format!("line {n}: empty"));
            continue;
        }
        let parsed: LineIn = match serde_json::from_str(&line) {
            Ok(p) => p,
            Err(e) => {
                problems.push(format!("line {n}: {e}"));
                continue;
            }
        };
        let e = parsed.into_event();
        if ids::machine_id(&e.machine_id).is_err() {
            problems.push(format!("line {n}: machine id {:?}", e.machine_id));
        }
        if ids::epoch(&e.epoch).is_err() {
            problems.push(format!("line {n}: epoch {:?}", e.epoch));
        }
        if e.kind.is_empty() || e.actor_kind.is_empty() || e.channel.is_empty() {
            problems.push(format!("line {n}: kind, actor kind or channel is empty"));
        }
        if !e.payload.is_object() {
            problems.push(format!("line {n}: payload is not an object"));
        }
        if let Some((seq, ts)) = prev {
            if e.seq != seq + 1 {
                problems.push(format!("line {n}: seq {} follows {seq}", e.seq));
            }
            if e.ts < ts {
                problems.push(format!("line {n}: time goes backwards"));
            }
        } else if e.seq < 1 {
            problems.push(format!("line {n}: seq {}", e.seq));
        }
        prev = Some((e.seq, e.ts));
        check.events += 1;
        check.first_seq.get_or_insert(e.seq);
        check.last_seq = Some(e.seq);
        if !check.epochs.contains(&e.epoch) {
            check.epochs.push(e.epoch.clone());
        }
        if !check.machines.contains(&e.machine_id) {
            check.machines.push(e.machine_id.clone());
        }
        each(e)?;
    }
    Ok((check, problems))
}

/// Checks a file of exported events on its own: every line is one event
/// row with exactly the exported fields, sequence numbers have no hole and
/// time does not go backwards. A file of a database this process holds
/// open is refused.
pub fn check_export(path: &Path) -> Result<ExportCheck> {
    let (check, problems) = read_export(path, |_| Ok(()))?;
    if problems.is_empty() {
        Ok(check)
    } else {
        Err(Error::Verify(problems))
    }
}

/// How a file of exported events compares with a store.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportCheck {
    pub file: ExportCheck,
    /// Events that are in the store and equal, field for field.
    pub same: u64,
    /// Events older than the oldest the store keeps.
    pub pruned_here: u64,
    /// Events newer than the store's head: the file knows more.
    pub ahead: u64,
    /// Sequence numbers where the store holds a different event (first 20).
    pub different: Vec<i64>,
}

impl ImportCheck {
    /// True when the file is a piece of this store's own history.
    pub fn agrees(&self) -> bool {
        self.different.is_empty() && self.ahead == 0
    }
}

/// The import check: reads a file of exported events and compares every
/// event with the store. Nothing is written; tables are never rebuilt from
/// events (data.md R1).
pub(crate) fn check_import(view: &View<'_>, path: &Path) -> Result<ImportCheck> {
    let oldest = schema::event_min_seq(view.conn)?;
    let head = schema::event_max_seq(view.conn)?;
    let mut out = ImportCheck::default();
    let mut window: Vec<Event> = Vec::new();
    let (file, problems) = read_export(path, |e| {
        if e.seq > head {
            out.ahead += 1;
            return Ok(());
        }
        if e.seq < oldest || oldest == 0 {
            out.pruned_here += 1;
            return Ok(());
        }
        if window.first().is_none_or(|w| w.seq > e.seq)
            || window.last().is_none_or(|w| w.seq < e.seq)
        {
            window = schema::events_after(view.conn, e.seq - 1, 1000)?;
        }
        match window.iter().find(|w| w.seq == e.seq) {
            Some(w) if *w == e => out.same += 1,
            _ => {
                if out.different.len() < 20 {
                    out.different.push(e.seq);
                }
            }
        }
        Ok(())
    })?;
    if !problems.is_empty() {
        return Err(Error::Verify(problems));
    }
    out.file = file;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishing_never_replaces_a_file_that_appeared_meanwhile() {
        // A backup looks for the destination first and publishes later.
        // This is the later step alone, with the name taken in between.
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join(".b.db.herd-tmp-1-0");
        let dest = dir.path().join("b.db");
        std::fs::write(&tmp, b"the new copy").unwrap();
        std::fs::write(&dest, b"somebody else's file").unwrap();
        match publish(&tmp, &dest) {
            Err(Error::Precondition {
                reason: "state", ..
            }) => {}
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(std::fs::read(&dest).unwrap(), b"somebody else's file");
        assert_eq!(std::fs::read(&tmp).unwrap(), b"the new copy");
        // A free name gets the file, and the temporary name is gone.
        let free = dir.path().join("c.db");
        publish(&tmp, &free).unwrap();
        assert_eq!(std::fs::read(&free).unwrap(), b"the new copy");
        assert!(!tmp.exists());
    }

    #[test]
    fn an_exclusive_rename_does_not_replace_either() {
        // The way a file is published where hard links do not exist.
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        let to = dir.path().join("to");
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&to, b"old").unwrap();
        let err = rename_exclusive(&from, &to).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "{err}");
        assert_eq!(std::fs::read(&to).unwrap(), b"old");
        assert_eq!(std::fs::read(&from).unwrap(), b"new");
        let free = dir.path().join("free");
        rename_exclusive(&from, &free).unwrap();
        assert_eq!(std::fs::read(&free).unwrap(), b"new");
        assert!(!from.exists());
    }

    #[test]
    fn temporary_names_are_recognised_exactly() {
        assert_eq!(
            temp_of(".herd.db.herd-tmp-4711-3"),
            Some((".herd.db.herd-tmp-4711-3", 4711))
        );
        assert_eq!(
            temp_of(".herd.db.herd-tmp-4711-3-journal"),
            Some((".herd.db.herd-tmp-4711-3", 4711))
        );
        assert_eq!(temp_of(".x.herd-tmp-1-0-wal"), Some((".x.herd-tmp-1-0", 1)));
        for other in [
            "herd.db.herd-tmp-4711-3",
            ".herd.db.herd-tmp-4711",
            ".herd.db.herd-tmp-4711-",
            ".herd.db.herd-tmp-x-3",
            ".herd.db.herd-tmp-4711-3-other",
            ".herd.db.herd-tmp-4711-3x",
            "herd.db",
            ".herd.db.tmp-4711-3",
        ] {
            assert_eq!(temp_of(other), None, "{other}");
        }
    }

    #[test]
    fn stale_temporary_files_are_swept_and_live_ones_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        // A process that has ended: its pid names nobody now.
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let dead = child.id();
        child.wait().unwrap();
        let me = std::process::id();
        let file = |name: String| {
            let p = dir.path().join(name);
            std::fs::write(&p, b"a full copy of the database").unwrap();
            p
        };
        let gone = [
            file(format!(".herd.db.herd-tmp-{dead}-0")),
            file(format!(".herd.db.herd-tmp-{dead}-0-journal")),
            // For another destination: a killed backup is not followed by
            // one to the same name.
            file(format!(".herd-2026-11-26.db.herd-tmp-{dead}-7")),
            // This process, and not something it is writing now.
            file(format!(".herd.db.herd-tmp-{me}-999999")),
        ];
        let in_use = Temp::beside(&dir.path().join("herd.db")).unwrap();
        std::fs::write(&in_use.path, b"being written").unwrap();
        let kept = [
            in_use.path.clone(),
            // Process 1 always exists.
            file(".herd.db.herd-tmp-1-0".to_string()),
            file("herd.db".to_string()),
            file(format!(".notes.tmp-{dead}-0")),
        ];
        sweep_stale_temps(dir.path());
        for p in &gone {
            assert!(!p.exists(), "{} was not swept", p.display());
        }
        for p in &kept {
            assert!(p.exists(), "{} was removed", p.display());
        }
        // Dropping a temporary file removes it.
        let path = in_use.path.clone();
        drop(in_use);
        assert!(!path.exists());
    }

    #[test]
    fn a_path_is_recognised_under_any_name() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("herd.db");
        std::fs::write(&db, b"x").unwrap();
        std::fs::write(dir.path().join("herd.db-wal"), b"x").unwrap();
        let dbs = [db.clone()];
        let refused = |p: &Path| refuse_files_of(&dbs, p, "path").is_err();
        for name in [
            "herd.db",
            "herd.db-wal",
            "herd.db-shm",
            "herd.db-journal",
            "herd.db.lock",
        ] {
            assert!(refused(&dir.path().join(name)), "{name}");
        }
        // A symbolic link and a hard link to the database, elsewhere.
        let other = tempfile::tempdir().unwrap();
        let soft = other.path().join("soft.jsonl");
        std::os::unix::fs::symlink(&db, &soft).unwrap();
        assert!(refused(&soft));
        let hard = other.path().join("hard.jsonl");
        std::fs::hard_link(dir.path().join("herd.db-wal"), &hard).unwrap();
        assert!(refused(&hard));
        // Through a symbolic link to the directory.
        let via = other.path().join("state");
        std::os::unix::fs::symlink(dir.path(), &via).unwrap();
        assert!(refused(&via.join("herd.db-journal")));
        // Anything else is fine.
        assert!(!refused(&dir.path().join("herd.db.v1-to-v2.backup")));
        assert!(!refused(&other.path().join("herd.db")));
    }
}

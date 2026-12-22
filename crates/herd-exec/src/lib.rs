//! herd's one executor.
//!
//! - The act check: [`submit_check`] (pure, wire.md section 8) and [`decide_for`], the one
//!   builder of `decide()`'s input from store state. herdd asks through
//!   [`ExecHandle::check`].
//! - `session.start`, `session.close` and `close.done` from intent to the end of the command;
//!   each failure leaves a stated end state. `worktree.remove` through `wt` ([`retire`]).
//! - The typing gate T1 to T9 ([`gate`]).
//! - Where new panes go: one tab per plan, workers split in by size ([`layout`]), and
//!   `herd layout tidy` for what is open already ([`ExecHandle::tidy`]).
//! - Seams: [`HerdrAccess`] (the observer's connection), [`VersionProbe`], [`Composer`],
//!   [`Layout`], [`Worktrees`].
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod acts;
mod check;
mod close;
mod dispatch;
pub mod gate;
mod judge;
pub mod layout;
mod merge;
mod notices;
mod panes;
pub mod rescue;
pub mod retire;
mod review;
mod rule_exec;
mod sandbox;
mod start;
mod supervisor;
mod tidy;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herd_profile::harness::Manifest;
use herd_profile::policy::{ActCheck, Decision};
use herd_profile::ActiveProfile;
use herd_protocol::act::{CheckCaller, Refusal};
use herd_protocol::{CommandKind, CommandStatus, ErrorCode, Home, Ms};
use herd_store::inject::{Clock, Entropy};
use herd_store::model::CommandFilter;
use herd_store::Store;
use herdr_client::{AgentInfo, Client};
use serde_json::{Map, Value};
use tokio::sync::{oneshot, watch};

pub use check::{decide_for, lane_pr, submit_check, Prepared};
pub use herd_protocol::act::Offer;

/// The executor's view of the herdr connection; herd's adapter implements it over the
/// observer's handle.
pub trait HerdrAccess: Send + Sync + 'static {
    /// The client, only while connected.
    fn client(&self) -> Option<Client>;
    /// The last `agent.list`.
    fn agents(&self) -> Arc<Vec<AgentInfo>>;
    /// Counter of applied polls.
    fn polls(&self) -> watch::Receiver<u64>;
    /// Ask the observer for a snapshot now.
    fn resync(&self);
    /// I14: another instance acts on this herdr: nothing that changes herdr is called.
    fn readonly(&self) -> bool;
    /// Connected and outside the reconnect grace (data.md section 5): only then do the
    /// stored bindings of earlier herdr lifetimes count.
    fn settled(&self) -> bool;
    /// While connected: when the herdr lifetime that answers began (its `herdr.connected`).
    /// A row bound at or after it holds a terminal id of this lifetime, so its binding is
    /// current even within the reconnect grace ([`gate::binding_current`]).
    fn connected_since(&self) -> Option<Ms> {
        None
    }
    /// While connected: the terminal ids herdr has listed since herdd connected. herdr never
    /// gives a terminal id out again, so a row bound to one of them, before a herdd restart
    /// too, is bound in the herdr lifetime that answers ([`gate::bound_this_lifetime`]).
    fn terminals(&self) -> Arc<BTreeSet<String>> {
        Arc::default()
    }
}

/// The version of a harness binary. May block: call it only through `spawn_blocking`.
pub trait VersionProbe: Send + Sync + 'static {
    /// The `x.y.z` version, or None when it cannot be found.
    fn version(&self, m: &Manifest) -> Option<String>;
}

/// Runs `<executable> <probe.version_args>` with a 2 s limit and keeps the first `x.y.z`, with
/// a build suffix that follows it (`2026.09.02-c22c1a3`). The executable is the program herdr
/// runs for the kind ([`Manifest::executable`]): `cursor-agent` for kind `cursor`.
///
/// The answer is cached per resolved binary and its file identity (path, size, mtime,
/// inode): a harness that updates itself in the background replaces the file, so the next
/// start probes again instead of trusting the version of the old binary.
#[derive(Default)]
pub struct ProcessVersionProbe {
    cache: Mutex<HashMap<(String, BinaryId), Option<String>>>,
}

/// What identifies one harness binary on disk.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BinaryId {
    path: PathBuf,
    len: u64,
    mtime_ns: i128,
    inode: u64,
}

impl BinaryId {
    /// `name` resolved on `PATH` (or taken as a path when it has a `/`), with its metadata.
    pub fn resolve(name: &str) -> Option<BinaryId> {
        use std::os::unix::fs::MetadataExt;
        let candidates: Vec<PathBuf> = if name.contains('/') {
            vec![PathBuf::from(name)]
        } else {
            std::env::var_os("PATH")
                .map(|p| std::env::split_paths(&p).map(|d| d.join(name)).collect())
                .unwrap_or_default()
        };
        for c in candidates {
            let Ok(path) = std::fs::canonicalize(&c) else {
                continue;
            };
            let Ok(md) = std::fs::metadata(&path) else {
                continue;
            };
            if !md.is_file() {
                continue;
            }
            return Some(BinaryId {
                path,
                len: md.len(),
                mtime_ns: md.mtime() as i128 * 1_000_000_000 + md.mtime_nsec() as i128,
                inode: md.ino(),
            });
        }
        None
    }
}

impl ProcessVersionProbe {
    /// A probe with an empty cache.
    pub fn new() -> Self {
        Self::default()
    }
}

/// The first `x.y.z` in a text, with the build suffix that follows it right after a `-`
/// (`2026.09.02-c22c1a3`): a date-numbered harness ships several builds a day, so the whole
/// string is the version the composer patterns were tested on. A word after a space, as in
/// `2.1.325 (Claude Code)`, is not part of it.
pub fn first_version(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let num = |c: u8| c.is_ascii_digit() || c == b'.';
    let mut i = 0;
    while i < b.len() {
        if !num(b[i]) {
            i += 1;
            continue;
        }
        // a run of digits and dots: ASCII only, so its ends are character boundaries
        let start = i;
        while i < b.len() && num(b[i]) {
            i += 1;
        }
        let word = &text[start..i];
        let parts: Vec<&str> = word.split('.').collect();
        if parts.len() >= 3 && parts[..3].iter().all(|p| !p.is_empty()) {
            let mut v = parts[..3].join(".");
            if parts.len() == 3 {
                if let Some(build) = text[i..].strip_prefix('-') {
                    let n = build
                        .find(|c: char| !c.is_ascii_alphanumeric())
                        .unwrap_or(build.len());
                    if n > 0 {
                        v.push('-');
                        v.push_str(&build[..n]);
                    }
                }
            }
            return Some(v);
        }
    }
    None
}

impl VersionProbe for ProcessVersionProbe {
    fn version(&self, m: &Manifest) -> Option<String> {
        let id = BinaryId::resolve(m.executable())?;
        let key = (m.id.clone(), id.clone());
        if let Some(v) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return v.clone();
        }
        let found = (|| {
            let mut child = std::process::Command::new(&id.path)
                .args(&m.probe.version_args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()?;
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let mut out = String::new();
            use std::io::Read;
            child.stdout.take()?.read_to_string(&mut out).ok()?;
            first_version(&out)
        })();
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        // Older identities of the same harness are stale.
        cache.retain(|(h, _), _| h != &m.id);
        cache.insert(key, found.clone());
        found
    }
}

/// Fixed versions by manifest id (tests: `claude` → `2.1.325`, `codex` → `0.154.0`).
pub struct FixedVersionProbe(pub BTreeMap<String, String>);

impl VersionProbe for FixedVersionProbe {
    fn version(&self, m: &Manifest) -> Option<String> {
        self.0.get(&m.id).cloned()
    }
}

/// The one lookup of composer and start-dialog patterns.
pub trait Composer: Send + Sync + 'static {
    /// A composer set exists for this exact version.
    fn knows(&self, harness: &str, version: &str) -> bool;
    /// Is the composer empty and nothing else on screen?
    fn check(
        &self,
        harness: &str,
        version: &str,
        read: &herd_composer::Read<'_>,
    ) -> herd_composer::Verdict;
    /// Is this screen a start-up dialog?
    fn start_dialog(
        &self,
        harness: &str,
        version: &str,
        read: &herd_composer::Read<'_>,
    ) -> Option<herd_composer::StartDialog>;
}

/// `herd_composer::check_builtin` and `start_dialog`.
pub struct BuiltinComposer;

impl Composer for BuiltinComposer {
    fn knows(&self, harness: &str, version: &str) -> bool {
        herd_composer::knows(harness, version)
    }
    fn check(
        &self,
        harness: &str,
        version: &str,
        read: &herd_composer::Read<'_>,
    ) -> herd_composer::Verdict {
        herd_composer::check_builtin(harness, version, read)
    }
    fn start_dialog(
        &self,
        harness: &str,
        version: &str,
        read: &herd_composer::Read<'_>,
    ) -> Option<herd_composer::StartDialog> {
        herd_composer::start_dialog(harness, version, read)
    }
}

pub use layout::{PlaceRequest, Placement, World};

/// Places sessions: the seam over [`layout::place`].
pub trait Layout: Send + Sync + 'static {
    /// Where `req` goes, given what herd owns in herdr now.
    fn place(&self, req: &PlaceRequest, world: &World) -> Placement;
}

/// The owner's layout ([`layout`]): one tab per plan in herd's workspace, the planner
/// top-left, workers and reviewers split in by size, overflow tabs after the plan's; the desk
/// and routines a tab each in their own workspaces.
pub struct PlanLayout;

impl Layout for PlanLayout {
    fn place(&self, req: &PlaceRequest, world: &World) -> Placement {
        layout::place(req, world)
    }
}

/// The `wt` seam. May block: call it only through `spawn_blocking`.
pub trait Worktrees: Send + Sync + 'static {
    /// Whether `wt` has a worktree for this branch of this repository.
    fn exists(&self, repo: &str, branch: &str) -> Result<bool, String>;

    /// Makes (or reuses) the worktree of `branch` in `repo` (`owner/name`; `wt` takes the
    /// name) and returns its path, which only `wt` names (wire.md section 12). `existing`:
    /// the branch exists on the remote already (`wt open`, a PR's branch); else `wt new`
    /// makes it from the default base. Err: `wt`'s error code and message.
    fn create(&self, repo: &str, branch: &str, existing: bool) -> Result<PathBuf, String> {
        let _ = (repo, branch, existing);
        Err("unsupported: this worktree seam makes no worktrees".into())
    }

    /// The row `wt ls NAME --json --offline` prints for the worktree at `path` of `repo`
    /// (`owner/name`): what is unsaved in it, who uses it, whether its branch is merged.
    /// None: `wt` lists no worktree there. Err: `wt` gave no answer herd can read.
    fn row(&self, repo: &str, path: &str) -> Result<Option<Value>, String> {
        let _ = (repo, path);
        Err("unsupported: this worktree seam reads no worktrees".into())
    }

    /// `wt rm PATH --json`: removes the worktree at `path` after `wt`'s own checks, and keeps
    /// its branch. Ok: `wt`'s result. Err: `<error.code>: <message>`.
    fn remove(&self, path: &str) -> Result<Value, String> {
        let _ = path;
        Err("unsupported: this worktree seam removes no worktrees".into())
    }

    /// What `wt` reads as made again by a build (`clean.regenerable_names` and
    /// `clean.regenerable_suffixes`): a rescue copies none of it. Empty when not known, and a
    /// rescue copies everything.
    fn rebuilt(&self) -> rescue::Rebuilt {
        rescue::Rebuilt::default()
    }
}

/// Runs `wt` with `WT_REPOS_DIR` and `WT_ROOT` from `[paths]`. `wt` reads its first argument
/// as the command, so `--json` always follows it. `crates/wt/tests/herd_seam.rs` runs this
/// against the built `wt`, so the two cannot drift apart.
pub struct WtCli {
    /// The `wt` binary.
    pub bin: PathBuf,
    /// `[paths].repos_root`.
    pub repos_root: PathBuf,
    /// `[paths].worktrees_root`.
    pub worktrees_root: PathBuf,
}

impl Worktrees for WtCli {
    /// `wt ls --json --offline`: herd reads only which branch of which repository has a
    /// worktree, so `wt` looks up no pull request for it.
    fn exists(&self, repo: &str, branch: &str) -> Result<bool, String> {
        let out = std::process::Command::new(&self.bin)
            .args(["ls", "--json", "--offline"])
            .env("WT_REPOS_DIR", &self.repos_root)
            .env("WT_ROOT", &self.worktrees_root)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("cannot run {}: {e}", self.bin.display()))?;
        if !out.status.success() {
            return Err(format!("wt ls exited {}", out.status));
        }
        let v: Value =
            serde_json::from_slice(&out.stdout).map_err(|e| format!("wt ls output: {e}"))?;
        let name = repo.rsplit('/').next().unwrap_or(repo);
        let mut found = false;
        walk(&v, &mut |o| {
            let b = o.get("branch").and_then(Value::as_str) == Some(branch);
            let r = o
                .get("repo")
                .and_then(Value::as_str)
                .is_none_or(|r| r == repo || r == name);
            if b && r {
                found = true;
            }
        });
        Ok(found)
    }

    fn create(&self, repo: &str, branch: &str, existing: bool) -> Result<PathBuf, String> {
        self.run_new(repo, branch, existing)
    }

    /// `wt ls NAME --json --offline`: no fetch and no pull request lookup; herd reads what is
    /// merged from its own forge facts.
    fn row(&self, repo: &str, path: &str) -> Result<Option<Value>, String> {
        let name = repo.rsplit('/').next().unwrap_or(repo);
        let result = self.answer(&["ls", name, "--json", "--offline"])?;
        let same = |p: &str| {
            p == path
                || std::fs::canonicalize(p)
                    .ok()
                    .zip(std::fs::canonicalize(path).ok())
                    .is_some_and(|(a, b)| a == b)
        };
        Ok(result["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["path"].as_str().is_some_and(same))
            .cloned())
    }

    fn remove(&self, path: &str) -> Result<Value, String> {
        self.answer(&["rm", path, "--json"])
    }

    /// From `wt config show --json`; empty when `wt` gives no answer.
    fn rebuilt(&self) -> rescue::Rebuilt {
        let Ok(v) = self.answer(&["config", "show", "--json"]) else {
            return rescue::Rebuilt::default();
        };
        let list = |k: &str| -> Vec<String> {
            v["values"][k]["value"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        };
        rescue::Rebuilt {
            names: list("clean.regenerable_names"),
            suffixes: list("clean.regenerable_suffixes"),
        }
    }
}

impl WtCli {
    /// Runs `wt ARGS` with the `[paths]` roots and reads its JSON envelope: the `result` on
    /// success, else `<error.code>: <message>`.
    fn answer(&self, args: &[&str]) -> Result<Value, String> {
        let out = std::process::Command::new(&self.bin)
            .args(args)
            .env("WT_REPOS_DIR", &self.repos_root)
            .env("WT_ROOT", &self.worktrees_root)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("cannot run {}: {e}", self.bin.display()))?;
        let verb = args.first().copied().unwrap_or("");
        let v: Value = serde_json::from_slice(&out.stdout)
            .map_err(|_| format!("wt {verb} exited {} without its JSON answer", out.status))?;
        if v["ok"] == true {
            return Ok(v["result"].clone());
        }
        let hint = match v["error"]["hint"].as_str() {
            Some(h) if !h.is_empty() => format!(" ({h})"),
            _ => String::new(),
        };
        Err(format!(
            "{}: {}{hint}",
            v["error"]["code"].as_str().unwrap_or("failed"),
            v["error"]["message"].as_str().unwrap_or("wt failed")
        ))
    }

    /// `wt new|open NAME BRANCH --json` with the `[paths]` roots, its JSON envelope read
    /// (wire.md section 12): the path on success, else `<error.code>: <message>`.
    fn run_new(&self, repo: &str, branch: &str, existing: bool) -> Result<PathBuf, String> {
        let name = repo.rsplit('/').next().unwrap_or(repo);
        let verb = if existing { "open" } else { "new" };
        let out = std::process::Command::new(&self.bin)
            .args([verb, name, branch, "--json"])
            .env("WT_REPOS_DIR", &self.repos_root)
            .env("WT_ROOT", &self.worktrees_root)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("cannot run {}: {e}", self.bin.display()))?;
        let v: Value = serde_json::from_slice(&out.stdout)
            .map_err(|_| format!("wt {verb} exited {} without its JSON answer", out.status))?;
        if v["ok"] == true {
            return v["result"]["path"]
                .as_str()
                .map(PathBuf::from)
                .ok_or_else(|| format!("wt {verb} named no path"));
        }
        let hint = match v["error"]["hint"].as_str() {
            Some(h) if !h.is_empty() => format!(" ({h})"),
            _ => String::new(),
        };
        Err(format!(
            "{}: {}{hint}",
            v["error"]["code"].as_str().unwrap_or("failed"),
            v["error"]["message"].as_str().unwrap_or("wt failed")
        ))
    }
}

fn walk(v: &Value, f: &mut dyn FnMut(&Map<String, Value>)) {
    match v {
        Value::Object(o) => {
            f(o);
            for x in o.values() {
                walk(x, f);
            }
        }
        Value::Array(a) => {
            for x in a {
                walk(x, f);
            }
        }
        _ => {}
    }
}

/// Polling intervals of the executor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecTimings {
    /// Readiness poll after `agent.start` (100 ms).
    pub readiness_poll: Duration,
    /// Turn-start poll after `agent.prompt` (100 ms).
    pub turn_poll: Duration,
}

impl Default for ExecTimings {
    fn default() -> Self {
        ExecTimings {
            readiness_poll: Duration::from_millis(100),
            turn_poll: Duration::from_millis(100),
        }
    }
}

/// What the executor works with.
#[derive(Clone)]
pub struct ExecDeps {
    /// The store.
    pub store: Store,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// Randomness (session ids, harness session UUIDs).
    pub entropy: Arc<dyn Entropy>,
    /// `HERD_HOME`.
    pub home: Home,
    /// The herdr connection.
    pub herdr: Arc<dyn HerdrAccess>,
    /// The profile herdd runs on.
    pub profile: watch::Receiver<Arc<ActiveProfile>>,
    /// Harness versions.
    pub versions: Arc<dyn VersionProbe>,
    /// Composer patterns.
    pub composer: Arc<dyn Composer>,
    /// Placement.
    pub layout: Arc<dyn Layout>,
    /// `wt`.
    pub worktrees: Arc<dyn Worktrees>,
    /// Absolute path of the herd binary: the pane `PATH` and the hook command.
    pub herd_exe: PathBuf,
    /// herdd's own `PATH`, appended after the herd binary's directory.
    pub daemon_path: Option<OsString>,
    /// Polling intervals.
    pub timings: ExecTimings,
    /// The forge client `pr.merge` reads and writes through, as the forge watcher's; None:
    /// no forge, and a `pr.merge` that runs fails.
    pub forge: Option<Arc<dyn herd_forge::GitHub>>,
}

pub(crate) struct Inner {
    pub(crate) deps: ExecDeps,
    in_flight: Mutex<HashSet<String>>,
    /// T4: one typing step per session at a time, held from the precheck through the turn
    /// start (or the agent leaving, for an exit line). An entry nobody holds is dropped the
    /// next time a lock is taken, so the map holds only sessions being typed into.
    session_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    held: Mutex<HashSet<String>>,
    /// Workspaces herd created, with the herdr lifetime (its `connected_since`) each was
    /// created in. A start adds a tab only to one of these: a label alone does not make a
    /// workspace herd's, because the owner may have one with the same label.
    own_workspaces: Mutex<HashMap<String, Ms>>,
    /// Terminals of the panes herd created, with the herdr lifetime each was created in. A
    /// workspace herd created counts as herd's only while herdr lists one of these in it:
    /// herdr may give a closed workspace's id to a new workspace of the owner's.
    own_terminals: Mutex<HashMap<String, Ms>>,
    /// Tabs herd made, with the herdr lifetime, workspace, group and number of each
    /// ([`TabNote`]). A tab counts as herd's only while it also holds a pane of herd's: herdr
    /// reuses tab ids.
    own_tabs: Mutex<HashMap<String, TabNote>>,
    /// Held while the start path places a pane (from reading herdr to noting the new pane
    /// herd's) and while `herd layout tidy` runs, so that starts in a row see each other's
    /// panes.
    pub(crate) place_lock: tokio::sync::Mutex<()>,
    /// Panes the start path made, while their start runs ([`panes::Starting`]).
    starting: Mutex<HashMap<String, panes::StartingPane>>,
    stopping: AtomicBool,
    cancel: watch::Sender<bool>,
    cancelled: Mutex<Vec<String>>,
    /// The `rule.exec` runs in flight, by the per-run token in their `HERD_RULE_RUN`: the
    /// command id herdd records as the cause of what the program files.
    pub(crate) rule_runs: Mutex<HashMap<String, String>>,
    /// The sessions whose hooks asked herdd for a message since herdd started
    /// (`session.deliver`), each with herd's waiter when one is connected now: a message
    /// for it goes there instead of being typed (harness.md section 5).
    hooks: Mutex<HashMap<String, Option<oneshot::Sender<Handoff>>>>,
    /// The sessions whose last stop herd's stop hook blocked with a message: their next stop
    /// gets nothing from herd (harness.md section 5).
    blocked_stops: Mutex<HashSet<String>>,
}

/// A message handed to one of a session's hooks (`session.deliver`): the text, and where
/// herdd says whether it wrote it to the hook.
pub type Handoff = (String, oneshot::Sender<bool>);

/// A tab herd made: the herdr lifetime it was made in, its workspace, the group it holds
/// ([`layout::Group::key`]; None for a tab of its own) and its number in the group (1 for
/// the first tab, 2 and up for overflow tabs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TabNote {
    pub(crate) since: Ms,
    pub(crate) workspace: String,
    pub(crate) group: Option<String>,
    pub(crate) n: u32,
}

/// Starts the executor.
pub struct Executor;

impl Executor {
    /// Spawns the executor's background tasks: retries of held commands on each new poll, and
    /// narrower srt network lists for running sessions when the owner approves them.
    pub fn spawn(deps: ExecDeps) -> ExecHandle {
        let (cancel, _) = watch::channel(false);
        let inner = Arc::new(Inner {
            deps,
            in_flight: Mutex::new(HashSet::new()),
            session_locks: Mutex::new(HashMap::new()),
            held: Mutex::new(HashSet::new()),
            own_workspaces: Mutex::new(HashMap::new()),
            own_terminals: Mutex::new(HashMap::new()),
            own_tabs: Mutex::new(HashMap::new()),
            place_lock: tokio::sync::Mutex::new(()),
            starting: Mutex::new(HashMap::new()),
            stopping: AtomicBool::new(false),
            cancel,
            cancelled: Mutex::new(Vec::new()),
            rule_runs: Mutex::new(HashMap::new()),
            hooks: Mutex::new(HashMap::new()),
            blocked_stops: Mutex::new(HashSet::new()),
        });
        let h = ExecHandle { inner };
        let bg = h.clone();
        tokio::spawn(async move { bg.retry_loop().await });
        let bg = h.clone();
        tokio::spawn(async move { bg.follow_sandbox_templates().await });
        h
    }
}

/// A handle on the executor. Cheap to clone.
#[derive(Clone)]
pub struct ExecHandle {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What became of one run of an approved command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ran {
    /// It ended, or it is not this executor's to run.
    Ended,
    /// Held before intent: it stays `approved` and runs again at the next poll.
    Held,
}

/// How a run step ends: the command's outcome.
pub(crate) enum End {
    Done(Value),
    Failed(String, Value),
    Unknown(String),
}

impl ExecHandle {
    /// The `rule.exec` command whose program runs with this `HERD_RULE_RUN` token now, if
    /// any: herdd records it as the cause of what that program's `herd` calls file.
    pub fn rule_run(&self, token: &str) -> Option<String> {
        lock(&self.inner.rule_runs).get(token).cloned()
    }

    /// [`Offer`]s for `sessions`, by session id: whether the owner's `pane.focus` passes for
    /// every row (herd's own, and one herd did not start), and the other reasons for
    /// the managed rows only. Probes the version of a harness only for a managed row that
    /// stores none, once per harness.
    pub async fn offers(
        &self,
        sessions: Vec<herd_store::model::Session>,
    ) -> BTreeMap<String, Offer> {
        let deps = &self.inner.deps;
        let profile = deps.profile.borrow().clone();
        let composer = deps.composer.clone();
        let mut versions = BTreeMap::new();
        for s in &sessions {
            if s.role.is_none() || s.harness_version.is_some() || versions.contains_key(&s.harness)
            {
                continue;
            }
            if let Some(v) = gate::probe_version(deps, &s.harness).await {
                versions.insert(s.harness.clone(), v);
            }
        }
        let prepared = Prepared {
            versions,
            worktree_exists: None,
            readonly: deps.herdr.readonly(),
            session_id: None,
            now: deps.clock.now_ms(),
            home: deps.home.clone(),
            connected_since: deps.herdr.connected_since(),
            settled: deps.herdr.settled(),
            terminals: deps.herdr.terminals(),
            live_harness_sessions: None,
            worktree_row: None,
            worktree_pr_before_head: None,
        };
        let owner = CheckCaller {
            actor: herd_protocol::ActorKind::Owner,
            session: None,
            role: None,
            owner_web: true,
            rule: None,
        };
        let deliveries: BTreeMap<String, &'static str> = sessions
            .iter()
            .filter(|s| s.role.is_some())
            .map(|s| (s.id.clone(), self.delivery(&profile, s)))
            .collect();
        deps.store
            .read(move |view| {
                let mut out = BTreeMap::new();
                for s in &sessions {
                    let mut params = Map::new();
                    params.insert("session".into(), Value::String(s.id.clone()));
                    let focus = check::focus_check(&params, &owner, view, &prepared);
                    let mut offer = Offer {
                        focusable: focus.is_ok(),
                        focus_refused: focus.err().map(|r| r.reason),
                        ..Offer::default()
                    };
                    if s.role.is_none() {
                        // herd acts on an agent it did not start only to focus its pane.
                        out.insert(s.id.clone(), offer);
                        continue;
                    }
                    offer.delivery = deliveries.get(&s.id).map(|d| d.to_string());
                    if s.state == herd_protocol::SessionState::Live
                        && !check::composer_tested(s, &profile, &*composer, &prepared)
                    {
                        for k in [CommandKind::PaneReply, CommandKind::SessionWake] {
                            offer
                                .unavailable
                                .insert(k.as_str().to_string(), "no_composer".into());
                        }
                    }
                    let resumable = profile
                        .manifests
                        .get(&s.harness)
                        .is_some_and(|m| !m.session.resume_args.is_empty());
                    let why = if s.harness_session_id.is_none() {
                        Some("no_harness_session")
                    } else if !resumable {
                        Some("no_resume")
                    } else {
                        None
                    };
                    if let Some(why) = why {
                        offer
                            .unavailable
                            .insert(CommandKind::SessionRestart.as_str().to_string(), why.into());
                    }
                    out.insert(s.id.clone(), offer);
                }
                Ok::<_, herd_store::Error>(out)
            })
            .await
            .unwrap_or_default()
    }

    /// What herdd's dispatch rule finds to do now ([`dispatch::due`]): the `dispatch.next`
    /// commands to file, for items that became ready, and the waiting ones to withdraw. One
    /// read of the store; nothing is written and herdr is not asked. While herdr is not
    /// connected there is nothing to file.
    pub async fn dispatch_due(&self) -> herd_protocol::act::DispatchDue {
        let deps = &self.inner.deps;
        let profile = deps.profile.borrow().clone();
        let now = deps.clock.now_ms();
        let herdr = dispatch::Herdr {
            connected: deps.herdr.connected_since().is_some(),
            readonly: deps.herdr.readonly(),
        };
        deps.store
            .read(move |view| dispatch::due(view, &profile, now, herdr))
            .await
            .unwrap_or_default()
    }

    /// The act check at submit and at approve (herdd calls it through its executor port).
    /// Resolves I/O first, outside any store call (version via `spawn_blocking`,
    /// `worktree_exists` via `spawn_blocking`, readonly), fixes the session id for
    /// `session.start` (`session_id` given: reuse it, at approve; None: a new `s_`+ULID),
    /// then runs [`submit_check`] and [`decide_for`] in one `store.read`.
    pub async fn check(
        &self,
        kind: CommandKind,
        params: &Map<String, Value>,
        caller: &CheckCaller,
        session_id: Option<String>,
    ) -> Result<ActCheck, Refusal> {
        let prepared = self.prepare(kind, params, session_id).await;
        let deps = &self.inner.deps;
        let profile = deps.profile.borrow().clone();
        let composer = deps.composer.clone();
        let params = params.clone();
        let caller = caller.clone();
        let res = deps
            .store
            .read(move |view| {
                Ok::<_, herd_store::Error>(
                    submit_check(
                        kind, &params, &caller, view, &profile, &*composer, &prepared,
                    )
                    .map(|facts| {
                        let decision =
                            decide_for(kind, &facts, &caller, view, &profile, prepared.now);
                        ActCheck { facts, decision }
                    }),
                )
            })
            .await;
        match res {
            Ok(r) => r,
            Err(e) => Err(Refusal {
                code: ErrorCode::Internal,
                reason: "store".into(),
                message: e.to_string(),
                stored: false,
            }),
        }
    }

    /// Resolves the I/O facts of a check.
    pub(crate) async fn prepare(
        &self,
        kind: CommandKind,
        params: &Map<String, Value>,
        session_id: Option<String>,
    ) -> Prepared {
        let deps = &self.inner.deps;
        let profile = deps.profile.borrow().clone();
        let now = deps.clock.now_ms();
        let mut prepared = Prepared {
            versions: BTreeMap::new(),
            worktree_exists: None,
            readonly: deps.herdr.readonly(),
            session_id: session_id.clone(),
            now,
            home: deps.home.clone(),
            connected_since: deps.herdr.connected_since(),
            settled: deps.herdr.settled(),
            terminals: deps.herdr.terminals(),
            live_harness_sessions: None,
            worktree_row: None,
            worktree_pr_before_head: None,
        };
        let harness = match kind {
            CommandKind::SessionStart => {
                match herd_protocol::kinds::SessionStart::from_map(params.clone()) {
                    Ok(p) => Some(
                        p.harness
                            .unwrap_or_else(|| check::role_cfg(&profile, p.role).default),
                    ),
                    Err(_) => None,
                }
            }
            CommandKind::DispatchNext => {
                match herd_protocol::kinds::DispatchNext::from_map(params.clone()) {
                    Ok(p) => Some(p.harness.unwrap_or_else(|| {
                        check::role_cfg(&profile, herd_protocol::Role::Worker).default
                    })),
                    Err(_) => None,
                }
            }
            CommandKind::PrSessionStart => {
                match herd_protocol::kinds::PrSessionStart::from_map(params.clone()) {
                    // A review's harness may follow its item's worker (`by_worker`).
                    Ok(p) => {
                        let pf = profile.clone();
                        deps.store
                            .read(move |v| {
                                Ok::<_, herd_store::Error>(check::pr_harness(v, &pf, &p))
                            })
                            .await
                            .ok()
                    }
                    Err(_) => None,
                }
            }
            // A review runs as a PR session on its item's pull request.
            CommandKind::ReviewStart => {
                let (pf, params) = (profile.clone(), params.clone());
                deps.store
                    .read(move |v| {
                        Ok::<_, herd_store::Error>(
                            review::as_pr_session(v, &params)?
                                .map(|q| check::pr_harness(v, &pf, &q)),
                        )
                    })
                    .await
                    .ok()
                    .flatten()
            }
            CommandKind::SessionClose
            | CommandKind::CloseDone
            | CommandKind::PaneReply
            | CommandKind::SessionWake
            | CommandKind::NudgeContinue
            | CommandKind::NudgeReport
            | CommandKind::NudgeCi
            | CommandKind::NudgeConflict
            | CommandKind::NudgeComments
            | CommandKind::SessionRestart => {
                let sid = params
                    .get("session")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                match sid {
                    Some(sid) => deps
                        .store
                        .read(move |v| v.session(&sid))
                        .await
                        .ok()
                        .flatten()
                        .map(|s| s.harness),
                    None => None,
                }
            }
            _ => None,
        };
        if let Some(h) = harness {
            if let Some(m) = profile.manifests.get(&h).cloned() {
                let probe = deps.versions.clone();
                if let Ok(Some(v)) = tokio::task::spawn_blocking(move || probe.version(&m)).await {
                    prepared.versions.insert(h, v);
                }
            }
        }
        // `worktree.remove`: what `wt` says of the session's worktree now.
        if kind == CommandKind::WorktreeRemove {
            let sid = params
                .get("session")
                .and_then(Value::as_str)
                .map(str::to_string);
            let target = match sid {
                Some(sid) => deps
                    .store
                    .read(move |v| Ok::<_, herd_store::Error>(retire::target(v, &sid)))
                    .await
                    .ok()
                    .flatten(),
                None => None,
            };
            if let Some((repo, path)) = target {
                let wt = deps.worktrees.clone();
                let row = tokio::task::spawn_blocking(move || wt.row(&repo, &path))
                    .await
                    .unwrap_or_else(|e| Err(format!("the call was lost: {e}")));
                // A merged pull request at another head: is the worktree after it?
                let sid = params
                    .get("session")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_default();
                let pr = deps
                    .store
                    .read(move |v| Ok::<_, herd_store::Error>(retire::pr_of(v, &sid)))
                    .await
                    .ok()
                    .flatten();
                let heads = match (&row, pr) {
                    (Ok(Some(r)), Some((state, pr_head))) if state == "merged" => {
                        // Asked in the worktree itself: it shares the repository's commits.
                        match (r["path"].as_str(), r["head"].as_str()) {
                            (Some(rp), Some(h)) if !h.is_empty() && !pr_head.starts_with(h) => {
                                Some((rp.to_string(), pr_head, h.to_string()))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some((rp, pr_head, head)) = heads {
                    prepared.worktree_pr_before_head = tokio::task::spawn_blocking(move || {
                        retire::is_ancestor(&rp, &pr_head, &head)
                    })
                    .await
                    .ok()
                    .flatten();
                }
                prepared.worktree_row = Some(row);
            }
        }
        if matches!(kind, CommandKind::PrSessionStart | CommandKind::ReviewStart)
            && prepared.session_id.is_none()
        {
            let mut r = [0u8; 10];
            deps.entropy.fill(&mut r);
            prepared.session_id = Some(herd_protocol::ids::new_session_id(now, r));
        }
        // A `dispatch.next` is checked as the start of its item's worker.
        if matches!(kind, CommandKind::SessionStart | CommandKind::DispatchNext) {
            // worktree_exists: only for an item that names a repository and a branch.
            let item = params
                .get("item")
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Some(item) = item {
                let row = deps.store.read(move |v| v.item(&item)).await.ok().flatten();
                if let Some(i) = row {
                    if let (Some(repo), Some(branch)) = (i.repo, i.branch) {
                        let wt = deps.worktrees.clone();
                        if let Ok(Ok(found)) =
                            tokio::task::spawn_blocking(move || wt.exists(&repo, &branch)).await
                        {
                            prepared.worktree_exists = Some(found);
                        }
                    }
                }
            }
            // A resume: which harness sessions herdr's agents run now, read fresh (a listing
            // call; no pane is named or acted on).
            if params.get("resume").is_some_and(|v| v.is_string()) {
                if let Some(client) = deps.herdr.client() {
                    if let Ok(rows) = client.agent_list().await {
                        prepared.live_harness_sessions = Some(
                            rows.items
                                .into_iter()
                                .filter_map(|a| {
                                    a.agent_session
                                        .filter(|r| !r.value.is_empty())
                                        .map(|r| (r.value, a.pane_id))
                                })
                                .collect(),
                        );
                    }
                }
            }
            if prepared.session_id.is_none() {
                let mut r = [0u8; 10];
                deps.entropy.fill(&mut r);
                prepared.session_id = Some(herd_protocol::ids::new_session_id(now, r));
            }
        }
        prepared
    }

    /// Runs an approved act command. A second call for an id in flight is ignored.
    pub fn run(&self, command_id: &str) {
        if self.inner.stopping.load(Ordering::SeqCst) {
            return;
        }
        if !lock(&self.inner.in_flight).insert(command_id.to_string()) {
            return;
        }
        lock(&self.inner.held).remove(command_id);
        let me = self.clone();
        let id = command_id.to_string();
        tokio::spawn(async move {
            let held = me.run_one(&id).await;
            // Out of `in_flight` first, then held: a poll in between finds nothing to retry
            // and the next one runs it. The other order lets a poll drain the held entry
            // while `run` still ignores the id, and the command waits for its expiry.
            lock(&me.inner.in_flight).remove(&id);
            if held == Ran::Held {
                lock(&me.inner.held).insert(id);
            }
        });
    }

    async fn run_one(&self, id: &str) -> Ran {
        let cid = id.to_string();
        let cmd = match self.inner.deps.store.read(move |v| v.command(&cid)).await {
            Ok(Some(c)) => c,
            _ => return Ran::Ended,
        };
        if cmd.status != CommandStatus::Approved {
            return Ran::Ended;
        }
        match CommandKind::parse(&cmd.kind) {
            Ok(
                CommandKind::SessionStart
                | CommandKind::PrSessionStart
                | CommandKind::DispatchNext
                | CommandKind::ReviewStart,
            ) => {
                start::run(self, cmd).await;
                Ran::Ended
            }
            Ok(k @ (CommandKind::SessionClose | CommandKind::CloseDone)) => {
                close::run(self, cmd, k).await
            }
            Ok(CommandKind::WorktreeRemove) => retire::run(self, cmd).await,
            Ok(CommandKind::PaneFocus) => acts::focus(self, cmd).await,
            Ok(k @ (CommandKind::PaneMove | CommandKind::PaneSwap | CommandKind::PaneResize)) => {
                acts::arrange(self, cmd, k).await
            }
            Ok(
                k @ (CommandKind::PaneReply
                | CommandKind::SessionWake
                | CommandKind::NudgeContinue
                | CommandKind::NudgeReport
                | CommandKind::NudgeCi
                | CommandKind::NudgeConflict
                | CommandKind::NudgeComments),
            ) => acts::typed(self, cmd, k).await,
            Ok(CommandKind::SessionRestart) => acts::restart(self, cmd).await,
            Ok(CommandKind::RuleExec) => rule_exec::run(self, cmd).await,
            Ok(CommandKind::PrMerge) => merge::run(self, cmd).await,
            _ => Ran::Ended,
        }
    }

    /// Runs every approved, unexpired act command in the store.
    pub fn rescan(&self) {
        let me = self.clone();
        tokio::spawn(async move {
            let ids = me
                .inner
                .deps
                .store
                .read(|v| {
                    v.commands(&CommandFilter {
                        statuses: vec![CommandStatus::Approved],
                        ..CommandFilter::default()
                    })
                })
                .await
                .unwrap_or_default();
            for c in ids {
                me.run(&c.id);
            }
        });
    }

    /// Nothing in flight and nothing held that could run now (for tests).
    pub async fn settled(&self) {
        loop {
            if lock(&self.inner.in_flight).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Stops taking work, waits up to `wait` for what runs, then drops what still runs:
    /// each such command is finished `unknown` with reason `shutdown`. Returns those ids
    /// (herdd raises one notice each).
    pub async fn shutdown(self, wait: Duration) -> Vec<String> {
        self.inner.stopping.store(true, Ordering::SeqCst);
        let deadline = tokio::time::Instant::now() + wait;
        while !lock(&self.inner.in_flight).is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = self.inner.cancel.send(true);
        let hard = tokio::time::Instant::now() + Duration::from_secs(5);
        while !lock(&self.inner.in_flight).is_empty() && tokio::time::Instant::now() < hard {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::mem::take(&mut *lock(&self.inner.cancelled))
    }

    /// Resolves when the executor is shutting down and drops running work.
    pub(crate) async fn cancelled(&self) {
        let mut rx = self.inner.cancel.subscribe();
        loop {
            if *rx.borrow_and_update() {
                return;
            }
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    pub(crate) fn note_cancelled(&self, id: &str) {
        lock(&self.inner.cancelled).push(id.to_string());
    }

    async fn retry_loop(&self) {
        let mut polls = self.inner.deps.herdr.polls();
        loop {
            if polls.changed().await.is_err() {
                tokio::time::sleep(Duration::from_millis(200)).await;
                polls = self.inner.deps.herdr.polls();
                continue;
            }
            if self.inner.stopping.load(Ordering::SeqCst) {
                return;
            }
            let held: Vec<String> = lock(&self.inner.held).drain().collect();
            for id in held {
                self.run(&id);
            }
        }
    }

    pub(crate) fn now(&self) -> Ms {
        self.inner.deps.clock.now_ms()
    }

    /// Drops the rescues of removed worktrees made more than `days` days ago
    /// ([`rescue::prune`]).
    pub async fn prune_rescues(&self, days: u32) {
        let (root, now) = (rescue::dir(&self.inner.deps.home), self.now());
        let _ = tokio::task::spawn_blocking(move || rescue::prune(&root, now, days)).await;
    }

    /// `session.deliver` from the stop hook of `session`, at the end of a turn: the oldest
    /// message herd has approved for it and not typed yet, if one passes its checks now,
    /// arrives on the receiver; nothing (the sender dropped) otherwise. The executor ends
    /// the command once the socket says whether it wrote the text to the hook.
    ///
    /// herd never blocks two stops in a row: nothing when Claude continues because a stop
    /// hook blocked (`stop_hook_active`) and the block was herd's own. Claude sets
    /// `stop_hook_active` in a turn herd's waiter woke too, since the waiter is a `Stop`
    /// hook, so the flag alone would keep the stop hook from ever carrying a message there.
    pub fn deliver_stop(
        &self,
        session: &str,
        harness: &str,
        stop_hook_active: bool,
    ) -> oneshot::Receiver<Handoff> {
        let (tx, rx) = oneshot::channel();
        if self.hook_delivers(harness) {
            lock(&self.inner.hooks)
                .entry(session.to_string())
                .or_default();
            let blocked_last = lock(&self.inner.blocked_stops).remove(session);
            if stop_hook_active && blocked_last {
                return rx;
            }
            let me = self.clone();
            let sid = session.to_string();
            tokio::spawn(async move { acts::at_stop(&me, sid, tx).await });
        }
        rx
    }

    /// `session.deliver` from herd's waiter of `session`, while it rests: the next message
    /// herd would type into it arrives on the receiver instead (harness.md section 5). A
    /// later waiter of the same session takes over: this one's sender is dropped. The held
    /// commands run again at once, so one the screen held (your draft) goes to the waiter
    /// without waiting for the next poll.
    pub fn deliver_wait(&self, session: &str, harness: &str) -> oneshot::Receiver<Handoff> {
        let (tx, rx) = oneshot::channel();
        if self.hook_delivers(harness) {
            lock(&self.inner.hooks).insert(session.to_string(), Some(tx));
            let held: Vec<String> = lock(&self.inner.held).drain().collect();
            for id in held {
                self.run(&id);
            }
        }
        rx
    }

    /// Whether the harness's manifest takes herd's messages through its hooks.
    pub(crate) fn hook_delivers(&self, harness: &str) -> bool {
        self.inner
            .deps
            .profile
            .borrow()
            .manifests
            .get(harness)
            .is_some_and(|m| m.wake.deliver == herd_profile::harness::Deliver::Hook)
    }

    /// Whether herd's waiter of `session` is connected now.
    pub(crate) fn waiting(&self, session: &str) -> bool {
        lock(&self.inner.hooks)
            .get(session)
            .is_some_and(|w| w.as_ref().is_some_and(|tx| !tx.is_closed()))
    }

    /// Notes that herd's stop hook blocked the session's stop with a message.
    pub(crate) fn note_blocked_stop(&self, session: &str) {
        lock(&self.inner.blocked_stops).insert(session.to_string());
    }

    /// The waiter of `session`, taken: it gets one message.
    pub(crate) fn take_waiter(&self, session: &str) -> Option<oneshot::Sender<Handoff>> {
        lock(&self.inner.hooks)
            .get_mut(session)
            .and_then(Option::take)
            .filter(|tx| !tx.is_closed())
    }

    /// How herd's messages reach `s` now (`sessions.list`): `hook` while its hooks take them
    /// (its waiter is connected, or it works and its stop hook asked before), else `keys`.
    fn delivery(&self, profile: &ActiveProfile, s: &herd_store::model::Session) -> &'static str {
        let by_hook = profile
            .manifests
            .get(&s.harness)
            .is_some_and(|m| m.wake.deliver == herd_profile::harness::Deliver::Hook);
        let asked = lock(&self.inner.hooks).contains_key(&s.id);
        if by_hook && asked && (self.waiting(&s.id) || !s.status.is_resting()) {
            "hook"
        } else {
            "keys"
        }
    }

    /// The typing lock of one session (T4). Entries nobody holds are dropped first: a
    /// holder keeps its `Arc` for as long as it holds the lock, so a dropped entry is never
    /// locked.
    pub(crate) fn session_lock(&self, session: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = lock(&self.inner.session_locks);
        locks.retain(|_, l| Arc::strong_count(l) > 1);
        locks.entry(session.to_string()).or_default().clone()
    }

    /// Whether herd created this workspace in the herdr lifetime that began at `since`.
    pub(crate) fn own_workspace(&self, id: &str, since: Option<Ms>) -> bool {
        since.is_some() && lock(&self.inner.own_workspaces).get(id).copied() == since
    }

    /// Notes a workspace herd just created in the herdr lifetime that began at `since`.
    pub(crate) fn note_own_workspace(&self, id: &str, since: Option<Ms>) {
        if let Some(since) = since {
            lock(&self.inner.own_workspaces).insert(id.to_string(), since);
        }
    }

    /// Whether herd created a pane with this terminal in the herdr lifetime that began at
    /// `since`.
    pub(crate) fn own_terminal(&self, terminal: &str, since: Option<Ms>) -> bool {
        since.is_some() && lock(&self.inner.own_terminals).get(terminal).copied() == since
    }

    /// Notes the terminal of a pane herd just created in the herdr lifetime that began at
    /// `since`.
    pub(crate) fn note_own_terminal(&self, terminal: &str, since: Option<Ms>) {
        if let Some(since) = since {
            lock(&self.inner.own_terminals).insert(terminal.to_string(), since);
        }
    }

    /// Notes a tab herd just made in the herdr lifetime that began at `since`.
    pub(crate) fn note_own_tab(
        &self,
        id: &str,
        since: Option<Ms>,
        workspace: &str,
        group: Option<String>,
        n: u32,
    ) {
        if let Some(since) = since {
            lock(&self.inner.own_tabs).insert(
                id.to_string(),
                TabNote {
                    since,
                    workspace: workspace.to_string(),
                    group,
                    n,
                },
            );
        }
    }

    /// The note of a tab herd made in the herdr lifetime that began at `since`.
    pub(crate) fn tab_note(&self, id: &str, since: Option<Ms>) -> Option<TabNote> {
        let since = since?;
        lock(&self.inner.own_tabs)
            .get(id)
            .filter(|n| n.since == since)
            .cloned()
    }

    /// Every tab herd made in the herdr lifetime that began at `since`.
    pub(crate) fn tab_notes(&self, since: Option<Ms>) -> HashMap<String, TabNote> {
        let Some(since) = since else {
            return HashMap::new();
        };
        lock(&self.inner.own_tabs)
            .iter()
            .filter(|(_, n)| n.since == since)
            .map(|(id, n)| (id.clone(), n.clone()))
            .collect()
    }

    /// Gives a tab of herd's another number in its group; false when it is not one.
    pub(crate) fn renumber_tab(&self, id: &str, since: Option<Ms>, n: u32) -> bool {
        match lock(&self.inner.own_tabs).get_mut(id) {
            Some(note) if Some(note.since) == since => {
                note.n = n;
                true
            }
            _ => false,
        }
    }

    /// Notes a pane the start path made, while its start runs.
    pub(crate) fn note_starting(&self, pane: &str, sp: panes::StartingPane) {
        if sp.since != 0 {
            lock(&self.inner.starting).insert(pane.to_string(), sp);
        }
    }

    /// The start of that pane ended.
    pub(crate) fn done_starting(&self, pane: &str) {
        lock(&self.inner.starting).remove(pane);
    }

    /// The panes starts run in now, made in the herdr lifetime that began at `since`.
    pub(crate) fn starting(&self, since: Option<Ms>) -> HashMap<String, panes::StartingPane> {
        let Some(since) = since else {
            return HashMap::new();
        };
        lock(&self.inner.starting)
            .iter()
            .filter(|(_, sp)| sp.since == since)
            .map(|(p, sp)| (p.clone(), sp.clone()))
            .collect()
    }

    /// Forgets a tab herdr closed.
    pub(crate) fn forget_tab(&self, id: &str) {
        lock(&self.inner.own_tabs).remove(id);
    }

    /// `herd layout tidy` (`layout.tidy`): herd's own live planner, worker and reviewer panes
    /// regrouped into one tab per plan ([`layout`]); with `apply` false, only the plan. The
    /// caller is the owner or a `local` shell (herdd checks). Answers the plan, and what was
    /// done.
    pub async fn tidy(&self, apply: bool) -> Result<Value, Refusal> {
        tidy::run(self, apply).await
    }

    /// How many typing lock entries the executor keeps now, held or not (for tests).
    pub fn typing_locks(&self) -> usize {
        lock(&self.inner.session_locks).len()
    }

    /// The act check of a stored command, as its submitter (data.md section 7: approval
    /// runs the full `decide()` for the command as it was sent, not for the approver).
    pub async fn check_stored(&self, command_id: &str) -> Result<ActCheck, Refusal> {
        let cid = command_id.to_string();
        let stored = self
            .inner
            .deps
            .store
            .read(move |v| {
                let Some(cmd) = v.command(&cid)? else {
                    return Ok::<_, herd_store::Error>(None);
                };
                let caller = check::caller_of(&cmd, v);
                Ok(Some((cmd, caller)))
            })
            .await;
        let (cmd, caller) = match stored {
            Ok(Some(x)) => x,
            Ok(None) => {
                return Err(Refusal {
                    code: ErrorCode::NotFound,
                    reason: "not_found".into(),
                    message: format!("no command {command_id}"),
                    stored: false,
                })
            }
            Err(e) => {
                return Err(Refusal {
                    code: ErrorCode::Internal,
                    reason: "store".into(),
                    message: e.to_string(),
                    stored: false,
                })
            }
        };
        let kind = CommandKind::parse(&cmd.kind).map_err(|e| Refusal {
            code: ErrorCode::BadRequest,
            reason: "invalid".into(),
            message: e.to_string(),
            stored: false,
        })?;
        let params = match cmd.params.to_value() {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        self.check(kind, &params, &caller, cmd.session_id.clone())
            .await
    }

    /// The level and trace `decide()` gives a kind for a neutral caller (a `local` caller
    /// on the socket, no subject): what `herd policy show` prints. The same builder as
    /// enforcement ([`decide_for`]), so the shown level is the enforced one. For
    /// `session.start` the caller is a planner session, the one caller its level is for:
    /// any other caller's start stops at `click`. For `pr.merge` it is herd itself, for the
    /// same reason.
    pub async fn level(&self, kind: CommandKind) -> Decision {
        self.level_for(kind, None).await
    }

    /// [`ExecHandle::level`] for a command about `item`: the same neutral caller, with the
    /// item and its plan as the subject, so the trace says which lane the item is in, that
    /// lane's light and the grant behind it (`herd policy show KIND --item`). The subject has
    /// a repository only where a command of this kind takes one from its item
    /// (`check::shown_facts`). It names no session, so `[caps]` and the composer check are
    /// not in the answer. An item herd does not know counts as none here; `policy.show`
    /// answers `not_found` for one before it asks.
    pub async fn level_for(&self, kind: CommandKind, item: Option<String>) -> Decision {
        let deps = &self.inner.deps;
        let profile = deps.profile.borrow().clone();
        let now = deps.clock.now_ms();
        let caller = if kind == CommandKind::SessionStart {
            CheckCaller {
                actor: herd_protocol::ActorKind::Session,
                session: None,
                role: Some(herd_protocol::Role::Planner),
                owner_web: false,
                rule: None,
            }
        } else if matches!(kind, CommandKind::PrMerge | CommandKind::ReviewStart) {
            CheckCaller {
                actor: herd_protocol::ActorKind::Herdd,
                session: None,
                role: None,
                owner_web: false,
                rule: None,
            }
        } else {
            CheckCaller {
                actor: herd_protocol::ActorKind::Local,
                session: None,
                role: None,
                owner_web: false,
                rule: None,
            }
        };
        let r = deps
            .store
            .read(move |view| {
                let row = match &item {
                    Some(id) => view.item(id)?,
                    None => None,
                };
                let facts = match row {
                    Some(i) => check::shown_facts(kind, i, view),
                    None => herd_protocol::act::ActFacts::default(),
                };
                Ok::<_, herd_store::Error>(decide_for(kind, &facts, &caller, view, &profile, now))
            })
            .await;
        match r {
            Ok(d) => d,
            Err(_) => Decision {
                as_: herd_profile::policy::DecidedAs::Refused("store"),
                level: None,
                trace: Value::Array(Vec::new()),
                reason: Some("store".into()),
            },
        }
    }
}

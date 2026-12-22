//! The acceptance-test rig: a temp home, a scratch dir, the fake herdr,
//! herdd in process with RealEngines, the real `herd` binary through CleanCommand, and the
//! owner through WebOwner. Every blocking helper runs in `spawn_blocking`.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use herd::engines::RealEngines;
use herd_composer::ReadKind;
use herd_exec::{ExecTimings, VersionProbe, Worktrees};
use herd_protocol::{SessionState, Since};
use herd_store::model::{Command, Event, EventQuery, Session, SessionFilter};
use herd_testkit::{CleanCommand, Output, ProfileBuilder, TempHome, WebOwner};
use herdd::{ChannelOpener, Daemon, DaemonConfig, HerdrView, ShutdownReport, Timings};
use herdr_client::fake::{FakeHerdr, LaunchOutcome, LaunchPlan, PromptPlan};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

pub const CLAUDE: &str = "2.1.351";

/// The Claude idle screen (VisibleAnsi) from herd-composer's samples.
pub fn idle_screen() -> String {
    herd_composer::samples::screen("claude", CLAUDE, "idle-empty", ReadKind::VisibleAnsi)
        .expect("idle-empty sample")
        .to_string()
}

pub fn sample(label: &str) -> String {
    herd_composer::samples::screen("claude", CLAUDE, label, ReadKind::VisibleAnsi)
        .unwrap_or_else(|| panic!("sample {label}"))
        .to_string()
}

/// The default launch plan of the rig: ready at once, idle, the idle screen.
pub fn ready_plan() -> LaunchPlan {
    LaunchPlan {
        delay: Duration::ZERO,
        outcome: LaunchOutcome::Ready {
            status: AgentStatus::Idle,
            screen: Some(idle_screen()),
            session: None,
        },
    }
}

/// The default prompt plan: a short turn, then idle with the idle screen.
pub fn turn_plan() -> PromptPlan {
    PromptPlan::Turn {
        working_after: Duration::from_millis(50),
        working_for: Duration::from_millis(400),
        then: AgentStatus::Idle,
        screen_after: Some(idle_screen()),
    }
}

/// Harness versions by manifest id that a test can change (a harness that updates itself
/// in the background). Starts with Claude at `CLAUDE` and Codex at 0.154.0.
pub struct SwitchProbe(pub std::sync::Mutex<BTreeMap<String, String>>);

impl SwitchProbe {
    pub fn new() -> SwitchProbe {
        let mut versions = BTreeMap::new();
        versions.insert("claude".to_string(), CLAUDE.to_string());
        versions.insert("codex".to_string(), "0.154.0".to_string());
        SwitchProbe(std::sync::Mutex::new(versions))
    }
    pub fn set(&self, harness: &str, version: &str) {
        self.0
            .lock()
            .unwrap()
            .insert(harness.to_string(), version.to_string());
    }
}

impl VersionProbe for SwitchProbe {
    fn version(&self, m: &herd_profile::harness::Manifest) -> Option<String> {
        self.0.lock().unwrap().get(&m.id).cloned()
    }
}

struct NoWorktrees;
impl Worktrees for NoWorktrees {
    fn exists(&self, _repo: &str, _branch: &str) -> Result<bool, String> {
        Ok(false)
    }
}

/// A `wt` stand-in that makes a folder per branch under the worktrees root, as `wt new` and
/// `wt open` would, and keeps every call (repo, branch, existing).
pub struct FolderWorktrees {
    pub root: PathBuf,
    pub calls: Mutex<Vec<(String, String, bool)>>,
}

impl Worktrees for FolderWorktrees {
    fn exists(&self, _repo: &str, _branch: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn create(&self, repo: &str, branch: &str, existing: bool) -> Result<PathBuf, String> {
        self.calls
            .lock()
            .unwrap()
            .push((repo.to_string(), branch.to_string(), existing));
        let name = repo.rsplit('/').next().unwrap_or(repo);
        let p = self.root.join(name).join(branch.replace('/', "-"));
        std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
        Ok(p)
    }
}

pub fn herd_bin() -> PathBuf {
    std::fs::canonicalize(env!("CARGO_BIN_EXE_herd")).expect("herd binary")
}

pub fn test_timings() -> Timings {
    Timings {
        sse_keepalive: Duration::from_millis(1000),
        profile_scan: Duration::from_millis(200),
        spool_scan: Duration::from_millis(200),
        reconnect_grace: Duration::from_millis(500),
        gone_after_misses: 2,
        shutdown_wait: Duration::from_millis(500),
        herdr_poll_override: Some(Duration::from_millis(100)),
        layout_fresh: Duration::from_millis(200),
        rules_tick: Duration::from_millis(200),
        wake_grace_override: None,
        idle_stuck_override: None,
        supervisor_wait_override: None,
        plan_scan: Duration::from_millis(100),
        note_settle: Duration::from_millis(50),
        utc_offset_override: Some(0),
        // No nightly backup in a test unless it asks for one.
        backup_first: Duration::from_secs(3600),
        backup_check: Duration::from_secs(3600),
        ledger_scan: Duration::from_millis(200),
        grades_scan: Duration::from_millis(200),
        cleanup_scan: Duration::from_millis(200),
        comment_quiet: Duration::from_millis(1000),
    }
}

/// A built-in manifest with a shorter `ready_timeout_ms`, as a profile replacement.
pub fn claude_manifest(ready_ms: u64) -> String {
    let text = herd_profile::harness::builtin_text("claude").expect("claude manifest");
    text.replace(
        "ready_timeout_ms = 20000",
        &format!("ready_timeout_ms = {ready_ms}"),
    )
    .replace(
        "exit = { prompt = \"/exit\" }",
        "exit = { prompt = \"/exit\" }\nexit_timeout_ms = 1000",
    )
}

/// The system clock moved by a shift a test sets: time flows as usual, and a test jumps it
/// forward (schedules, `max_minutes`, the digest) without waiting.
#[derive(Debug, Default)]
pub struct ShiftClock(std::sync::atomic::AtomicI64);

impl ShiftClock {
    /// Moves the clock `ms` forward; returns the new time.
    pub fn advance(&self, ms: i64) -> i64 {
        self.0.fetch_add(ms, std::sync::atomic::Ordering::SeqCst);
        herd_store::inject::Clock::now_ms(self)
    }
}

impl herd_store::inject::Clock for ShiftClock {
    fn now_ms(&self) -> i64 {
        herd_store::inject::SystemClock.now_ms() + self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

pub struct Rig {
    /// The clock herdd runs on (no shift unless a test sets one).
    pub clock: Arc<ShiftClock>,
    pub home: TempHome,
    pub scratch: tempfile::TempDir,
    pub locks: PathBuf,
    pub fake: FakeHerdr,
    pub daemon: Option<Daemon>,
    pub urls: Option<std::sync::mpsc::Receiver<String>>,
    pub opener: Option<Arc<ChannelOpener>>,
    pub owner: Option<Arc<WebOwner>>,
    pub timings: Timings,
    pub versions: Arc<SwitchProbe>,
    /// The forge client herdd gets (none by default: the forge is off).
    pub forge: herdd::ForgeSetup,
    /// The `wt` seam herdd's executor gets (none that makes worktrees by default).
    pub worktrees: Option<Arc<dyn Worktrees>>,
    /// Where herdd finds Linear (Linear's own API by default; a test points it at a fake).
    pub linear: herdd::LinearSetup,
    /// herdd's own `PATH`, after the herd binary's folder on a pane's (`/usr/bin:/bin`).
    pub daemon_path: String,
}

impl Rig {
    /// A rig with the example profile written, herdd not started.
    pub async fn prepared() -> Rig {
        let fake = FakeHerdr::start().await.expect("fake herdr");
        fake.on_agent_start(ready_plan());
        fake.on_agent_prompt(turn_plan());
        Self::prepared_with(fake).await
    }

    /// A rig with the example profile, except that `session.start` is at `click`: the story
    /// tests exercise the owner's approve, and the shipped example runs a planner's spawn at
    /// `auto`. [`Rig::prepared_example`] keeps the example as shipped.
    pub async fn prepared_with(fake: FakeHerdr) -> Rig {
        Self::prepared_profile(fake, |b| {
            b.set("policy.toml", "levels.\"session.start\"", "click".into())
        })
        .await
    }

    /// A rig with `profiles/example/` as shipped (only the test settings of `for_tests`).
    pub async fn prepared_example() -> Rig {
        let fake = FakeHerdr::start().await.expect("fake herdr");
        fake.on_agent_start(ready_plan());
        fake.on_agent_prompt(turn_plan());
        Self::prepared_profile(fake, |b| b).await
    }

    /// A rig whose example profile `edit` changes before it is written.
    pub async fn prepared_profile(
        fake: FakeHerdr,
        edit: impl FnOnce(ProfileBuilder) -> ProfileBuilder,
    ) -> Rig {
        let home = herd_testkit::temp_home();
        let scratch = herd_testkit::test_dir();
        let locks = scratch.path().join("locks");
        std::fs::create_dir_all(&locks).unwrap();
        edit(ProfileBuilder::example().for_tests(fake.socket_path(), scratch.path()))
            .write(&home.home)
            .expect("write profile");
        let hdir = home.home.profile_dir().join("harness");
        std::fs::create_dir_all(&hdir).unwrap();
        std::fs::write(hdir.join("claude.toml"), claude_manifest(4000)).unwrap();
        Rig {
            clock: Arc::new(ShiftClock::default()),
            home,
            scratch,
            locks,
            fake,
            daemon: None,
            urls: None,
            opener: None,
            owner: None,
            timings: test_timings(),
            versions: Arc::new(SwitchProbe::new()),
            forge: herdd::ForgeSetup::default(),
            worktrees: None,
            linear: herdd::LinearSetup::default(),
            daemon_path: "/usr/bin:/bin".into(),
        }
    }

    /// A started rig with the profile acknowledged and herdr connected (grace over).
    pub async fn ready() -> Rig {
        let mut r = Rig::prepared().await;
        r.start().await;
        r.ack_all().await;
        r.wait_connected().await;
        r
    }

    pub fn config(&mut self) -> DaemonConfig {
        let (opener, rx) = ChannelOpener::new();
        let opener = Arc::new(opener);
        self.urls = Some(rx);
        self.opener = Some(opener.clone());
        DaemonConfig {
            home: self.home.home.clone(),
            herdr_socket_override: None,
            clock: self.clock.clone(),
            entropy: Arc::new(herd_store::inject::OsEntropy),
            opener,
            engines: Arc::new(RealEngines {
                versions: self.versions.clone(),
                composer: Arc::new(herd_exec::BuiltinComposer),
                layout: Arc::new(herd_exec::PlanLayout),
                worktrees: self
                    .worktrees
                    .clone()
                    .unwrap_or_else(|| Arc::new(NoWorktrees)),
                herd_exe: herd_bin(),
                daemon_path: Some(self.daemon_path.clone().into()),
                exec_timings: ExecTimings::default(),
            }),
            timings: self.timings,
            temp_roots: vec![
                std::env::temp_dir(),
                PathBuf::from("/tmp"),
                PathBuf::from("/private/tmp"),
            ],
            instance_lock_dir: self.locks.clone(),
            forge: self.forge.clone(),
            linear: self.linear.clone(),
        }
    }

    pub async fn start(&mut self) {
        let cfg = self.config();
        let d = Daemon::start(cfg).await.expect("herdd starts");
        self.daemon = Some(d);
        self.owner = None;
    }

    pub fn d(&self) -> &Daemon {
        self.daemon.as_ref().expect("daemon running")
    }

    pub async fn shutdown(&mut self) -> ShutdownReport {
        let d = self.daemon.take().expect("daemon running");
        d.shutdown().await
    }

    /// Runs the real `herd` binary (blocking, in spawn_blocking).
    pub async fn herd(&self, pane: Option<&str>, session: Option<&str>, args: &[&str]) -> Output {
        self.herd_in(pane, session, None, args).await
    }

    pub async fn herd_in(
        &self,
        pane: Option<&str>,
        session: Option<&str>,
        stdin: Option<&[u8]>,
        args: &[&str],
    ) -> Output {
        let bin = herd_bin();
        let mut c = CleanCommand::new(&bin, &self.home.home).path_prepend(bin.parent().unwrap());
        if let Some(p) = pane {
            c = c.pane(p);
        }
        if let Some(s) = session {
            c = c.herd_session(s);
        }
        if let Some(b) = stdin {
            c = c.stdin(b);
        }
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        tokio::task::spawn_blocking(move || {
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            c.run(&a)
        })
        .await
        .unwrap()
    }

    /// Runs `herd` in the background; join the handle for its output.
    pub fn herd_bg(
        &self,
        pane: Option<&str>,
        session: Option<&str>,
        args: &[&str],
    ) -> tokio::task::JoinHandle<Output> {
        let bin = herd_bin();
        let mut c = CleanCommand::new(&bin, &self.home.home).path_prepend(bin.parent().unwrap());
        if let Some(p) = pane {
            c = c.pane(p);
        }
        if let Some(s) = session {
            c = c.herd_session(s);
        }
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        tokio::task::spawn_blocking(move || {
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            c.run(&a)
        })
    }

    /// The first pane of the fake (the shell pane it starts with).
    pub fn first_pane(&self) -> String {
        self.fake
            .with_model(|m| m.snapshot().panes.items[0].pane_id.clone())
    }

    /// `herd web open`, the URL from the channel, `WebOwner::from_code_url`.
    pub async fn owner(&mut self) -> Arc<WebOwner> {
        if let Some(o) = &self.owner {
            return o.clone();
        }
        let out = self.herd(None, None, &["web", "open"]).await;
        assert_eq!(out.code, 0, "herd web open: {out:?}");
        let rx = self.urls.take().expect("url channel");
        let (url, rx) = tokio::task::spawn_blocking(move || {
            let u = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("a URL from web.open");
            (u, rx)
        })
        .await
        .unwrap();
        self.urls = Some(rx);
        let owner = tokio::task::spawn_blocking(move || WebOwner::from_code_url(&url))
            .await
            .unwrap()
            .expect("auth");
        let owner = Arc::new(owner);
        self.owner = Some(owner.clone());
        owner
    }

    pub async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let o = self.owner().await;
        let m = method.to_string();
        tokio::task::spawn_blocking(move || o.rpc(&m, params))
            .await
            .unwrap()
    }

    /// Approves every pending acknowledgement until none is left (the first is one ack of
    /// every file).
    pub async fn ack_all(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let show = self.rpc("policy.show", json!({})).await;
            let pending = show["result"]["pending"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if pending.is_empty() {
                return;
            }
            let mut ids: Vec<String> = pending
                .iter()
                .filter_map(|p| p["command"].as_str().map(str::to_string))
                .collect();
            ids.sort();
            ids.dedup();
            for id in ids {
                let r = self.rpc("cmd.approve", json!({"id": id})).await;
                assert!(r.get("result").is_some(), "approve ack {id}: {r}");
            }
            assert!(Instant::now() < deadline, "acks still pending: {show}");
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub async fn approve(&mut self, id: &str) -> Value {
        let r = self.rpc("cmd.approve", json!({"id": id})).await;
        assert!(r.get("result").is_some(), "approve {id}: {r}");
        r
    }

    /// Waits for herdr connected and the grace to end.
    pub async fn wait_connected(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !matches!(self.d().herdr(), HerdrView::Connected { .. }) {
            assert!(Instant::now() < deadline, "herdr never connected");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(self.timings.reconnect_grace + Duration::from_millis(250)).await;
    }

    /// Every event in the store.
    pub async fn events(&self) -> Vec<Event> {
        events_of(self.d().store()).await
    }

    pub async fn kinds(&self) -> Vec<String> {
        self.events().await.into_iter().map(|e| e.kind).collect()
    }

    pub async fn command(&self, id: &str) -> Command {
        let id = id.to_string();
        self.d()
            .store()
            .read(move |v| v.command(&id))
            .await
            .unwrap()
            .expect("command")
    }

    pub async fn session(&self, id: &str) -> Session {
        let id = id.to_string();
        self.d()
            .store()
            .read(move |v| v.session(&id))
            .await
            .unwrap()
            .expect("session")
    }

    pub async fn sessions(&self) -> Vec<Session> {
        self.d()
            .store()
            .read(|v| v.sessions(&SessionFilter::default()))
            .await
            .unwrap()
    }

    pub async fn live_sessions(&self) -> Vec<Session> {
        self.d()
            .store()
            .read(|v| {
                v.sessions(&SessionFilter {
                    states: vec![SessionState::Live],
                    ..SessionFilter::default()
                })
            })
            .await
            .unwrap()
    }

    /// Waits until `f` holds, polling every 50 ms.
    pub async fn until<F, Fut>(&self, what: &str, timeout: Duration, mut f: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let deadline = Instant::now() + timeout;
        loop {
            if f().await {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for: {what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Waits until a command reaches one of these statuses.
    pub async fn wait_status(&self, id: &str, statuses: &[&str], timeout: Duration) -> Command {
        let deadline = Instant::now() + timeout;
        loop {
            let c = self.command(id).await;
            if statuses.contains(&c.status.as_str()) {
                return c;
            }
            if Instant::now() >= deadline {
                let methods = self.fake.request_methods();
                panic!(
                    "command {id} is {} ({:?}), wanted {statuses:?}; herdr saw {methods:?}",
                    c.status, c.reason
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The fake's requests of one method.
    pub fn requests(&self, method: &str) -> Vec<herdr_client::fake::RecordedRequest> {
        self.fake
            .requests()
            .into_iter()
            .filter(|r| r.method == method)
            .collect()
    }

    /// The story up to a planner session: `herd register demo --create` (local), `herd plan
    /// demo`, approved; returns (planner session id, its pane).
    pub async fn planner(&mut self) -> (String, String) {
        let out = self
            .herd(
                None,
                None,
                &["register", "demo", "--create", "--title", "Demo plan"],
            )
            .await;
        assert_eq!(out.code, 0, "register --create: {out:?}");
        let out = self.herd(None, None, &["--json", "plan", "demo"]).await;
        assert_eq!(out.code, 8, "herd plan exits 8: {out:?}");
        let v: Value = serde_json::from_str(&out.stdout).unwrap();
        let id = v["command"]["id"].as_str().unwrap().to_string();
        self.approve(&id).await;
        let c = self
            .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
            .await;
        assert_eq!(c.status.as_str(), "done", "planner start: {c:?}");
        let sid = c.session_id.clone().unwrap();
        let s = self.session(&sid).await;
        let pane = s.pane_id.clone().unwrap();
        // The planner registers from its pane.
        let out = self
            .herd(Some(&pane), Some(&sid), &["register", "demo"])
            .await;
        assert_eq!(out.code, 0, "planner registers: {out:?}");
        // Let the planner's turn end.
        self.until("planner resting", Duration::from_secs(5), || async {
            self.session(&sid).await.status.is_resting()
        })
        .await;
        (sid, pane)
    }

    /// The planner adds `demo/3b` and spawns it; returns the spawn command id (suggested).
    pub async fn spawn_3b(&mut self, planner: &str, pane: &str) -> String {
        let out = self
            .herd(
                Some(pane),
                Some(planner),
                &[
                    "item",
                    "add",
                    "demo",
                    "3b",
                    "--title",
                    "Add the widget",
                    "--kind",
                    "task",
                ],
            )
            .await;
        assert_eq!(out.code, 0, "item add: {out:?}");
        let out = self
            .herd(Some(pane), Some(planner), &["--json", "spawn", "demo/3b"])
            .await;
        assert_eq!(out.code, 8, "spawn exits 8: {out:?}");
        let v: Value = serde_json::from_str(&out.stdout).unwrap();
        assert_eq!(v["command"]["status"], "suggested");
        assert_eq!(v["command"]["level"], "click");
        v["command"]["id"].as_str().unwrap().to_string()
    }

    /// The whole a4 story to a live worker: returns (planner, planner pane, worker, worker pane,
    /// spawn command id).
    pub async fn worker(&mut self) -> (String, String, String, String, String) {
        let (planner, ppane) = self.planner().await;
        let id = self.spawn_3b(&planner, &ppane).await;
        self.approve(&id).await;
        let c = self
            .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
            .await;
        assert_eq!(c.status.as_str(), "done", "worker start: {c:?}");
        let sid = c.session_id.clone().unwrap();
        let wpane = self.session(&sid).await.pane_id.unwrap();
        self.until("worker resting", Duration::from_secs(5), || async {
            self.session(&sid).await.status.is_resting()
        })
        .await;
        (planner, ppane, sid, wpane, id)
    }
}

/// How many events of a kind the store holds.
pub async fn count(r: &Rig, kind: &str) -> usize {
    r.kinds()
        .await
        .iter()
        .filter(|x| x.as_str() == kind)
        .count()
}

pub async fn events_of(store: &herd_store::Store) -> Vec<Event> {
    let mut out = Vec::new();
    let mut q = EventQuery::since(Since::Zero).limit(1000);
    loop {
        let page = store.events(q.clone()).await.unwrap();
        out.extend(page.events.iter().cloned());
        if !page.more {
            return out;
        }
        q = EventQuery::after(page.next).limit(1000);
    }
}

pub fn json_of(out: &Output) -> Value {
    serde_json::from_str(out.stdout.trim()).unwrap_or_else(|e| panic!("not JSON ({e}): {out:?}"))
}

pub fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

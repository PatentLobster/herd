//! The executor on the fake herdr, without herdd: one live worker row bound to the fake's
//! first pane, where an idle Claude with an empty composer runs. Shared by the gate and
//! close tests.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herd_composer::ReadKind;
use herd_exec::{
    BuiltinComposer, Composer, ExecDeps, ExecHandle, ExecTimings, Executor, HerdrAccess,
    PlanLayout, VersionProbe, Worktrees,
};
use herd_profile::harness::Manifest;
use herd_profile::ActiveProfile;
use herd_protocol::{CommandKind, Ms, Role, SessionStatus};
use herd_store::inject::Clock;
use herd_store::model::{Command, Decided, NewCommand, NewSession, Origin, Session, Subject};
use herd_store::{OpenOptions, Store};
use herdr_client::fake::FakeHerdr;
use herdr_client::{AgentInfo, AgentStatus, Client};
use serde_json::json;
use tokio::sync::watch;

pub const CLAUDE: &str = "2.1.351";

pub fn screen(label: &str) -> String {
    herd_composer::samples::screen("claude", CLAUDE, label, ReadKind::VisibleAnsi)
        .unwrap_or_else(|| panic!("sample {label}"))
        .to_string()
}

pub fn now() -> Ms {
    herd_store::inject::SystemClock.now_ms()
}

/// The herdr connection as the executor sees it; `settled` and `since` are set by tests.
pub struct Access {
    pub client: Client,
    /// herdr went away: no client.
    pub lost: AtomicBool,
    pub settled: AtomicBool,
    pub readonly: AtomicBool,
    pub since: Mutex<Option<Ms>>,
    /// The terminals herdr listed since the connection (none unless a test adds them).
    pub terminals: Mutex<BTreeSet<String>>,
    pub polls: watch::Sender<u64>,
    /// Run once, at the next `client()` call (which the executor makes only after intent for
    /// `pane.focus`): a test changes the store between the intent and the work there.
    #[allow(clippy::type_complexity)]
    pub on_client: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl HerdrAccess for Access {
    fn client(&self) -> Option<Client> {
        if let Some(f) = self.on_client.lock().unwrap().take() {
            f();
        }
        (!self.lost.load(Ordering::SeqCst)).then(|| self.client.clone())
    }
    fn agents(&self) -> Arc<Vec<AgentInfo>> {
        Arc::new(Vec::new())
    }
    fn polls(&self) -> watch::Receiver<u64> {
        self.polls.subscribe()
    }
    fn resync(&self) {}
    fn readonly(&self) -> bool {
        self.readonly.load(Ordering::SeqCst)
    }
    fn settled(&self) -> bool {
        self.settled.load(Ordering::SeqCst)
    }
    fn connected_since(&self) -> Option<Ms> {
        *self.since.lock().unwrap()
    }
    fn terminals(&self) -> Arc<BTreeSet<String>> {
        Arc::new(self.terminals.lock().unwrap().clone())
    }
}

/// Versions by manifest id that a test can change (a harness that updates itself), with a
/// hook run on each probe (the executor probes while it prepares a command's checks, before
/// its intent).
#[derive(Default)]
pub struct SwitchProbe {
    pub versions: Mutex<BTreeMap<String, String>>,
    #[allow(clippy::type_complexity)]
    pub on_probe: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl SwitchProbe {
    pub fn set(&self, harness: &str, version: &str) {
        self.versions
            .lock()
            .unwrap()
            .insert(harness.to_string(), version.to_string());
    }
}

impl VersionProbe for SwitchProbe {
    fn version(&self, m: &Manifest) -> Option<String> {
        if let Some(f) = self.on_probe.lock().unwrap().as_ref() {
            f();
        }
        self.versions.lock().unwrap().get(&m.id).cloned()
    }
}

/// `BuiltinComposer`, with a hook run after each composer check (with the count of checks
/// so far) and an optional delay inside each check.
#[derive(Default)]
pub struct HookComposer {
    pub checks: AtomicUsize,
    pub delay: Mutex<Duration>,
    #[allow(clippy::type_complexity)]
    pub after_check: Mutex<Option<Box<dyn Fn(usize) + Send + Sync>>>,
}

impl Composer for HookComposer {
    fn knows(&self, harness: &str, version: &str) -> bool {
        BuiltinComposer.knows(harness, version)
    }
    fn check(
        &self,
        harness: &str,
        version: &str,
        read: &herd_composer::Read<'_>,
    ) -> herd_composer::Verdict {
        let v = BuiltinComposer.check(harness, version, read);
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        let n = self.checks.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(f) = self.after_check.lock().unwrap().as_ref() {
            f(n);
        }
        v
    }
    fn start_dialog(
        &self,
        harness: &str,
        version: &str,
        read: &herd_composer::Read<'_>,
    ) -> Option<herd_composer::StartDialog> {
        BuiltinComposer.start_dialog(harness, version, read)
    }
}

struct NoWorktrees;
impl Worktrees for NoWorktrees {
    fn exists(&self, _: &str, _: &str) -> Result<bool, String> {
        Ok(false)
    }
}

pub struct Fx {
    pub fake: Arc<FakeHerdr>,
    pub store: Store,
    pub access: Arc<Access>,
    pub versions: Arc<SwitchProbe>,
    pub composer: Arc<HookComposer>,
    pub exec: ExecHandle,
    pub pane: String,
    pub terminal: String,
    pub session: Session,
    _keep: (
        herd_testkit::TempHome,
        tempfile::TempDir,
        watch::Sender<Arc<ActiveProfile>>,
    ),
}

/// The probe answers `CLAUDE`; the row stores no start version.
pub async fn fx() -> Fx {
    fx_with(CLAUDE, None).await
}

/// `disk`: what the version probe answers; `started`: the version stored on the row.
pub async fn fx_with(disk: &str, started: Option<&str>) -> Fx {
    let fake = Arc::new(FakeHerdr::start().await.expect("fake herdr"));
    let pane = fake.with_model(|m| m.snapshot().panes.items[0].pane_id.clone());
    fake.with_model(|m| {
        assert!(m.add_agent(&pane, Some("demo-a"), "claude", AgentStatus::Idle));
        assert!(m.set_screen(&pane, &screen("idle-empty")));
    });
    let client = fake.client();
    let terminal = client.agent_get(&pane).await.unwrap().terminal_id;
    let dir = herd_testkit::test_dir();
    let (store, _) = Store::open(OpenOptions::new(
        dir.path().join("herd.db"),
        "7f3a9c21",
        "example",
    ))
    .expect("store");
    let (p2, t2) = (pane.clone(), terminal.clone());
    let started = started.map(str::to_string);
    let session = store
        .write(Origin::herdd(), move |tx| {
            let mut new = NewSession::new("claude", Some(Role::Worker));
            new.name = Some("demo-a".into());
            new.harness_version = started;
            let s = tx.create_session(new)?;
            tx.bind_session(&s.id, &t2, &p2, false)?;
            tx.set_session_status(&s.id, SessionStatus::Idle, None, None)?;
            Ok::<_, herd_store::Error>(tx.session(&s.id)?.unwrap())
        })
        .await
        .unwrap();
    let (polls, _) = watch::channel(0);
    let access = Arc::new(Access {
        client,
        lost: AtomicBool::new(false),
        settled: AtomicBool::new(true),
        readonly: AtomicBool::new(false),
        // Connected well before the row was bound.
        since: Mutex::new(Some(now() - 60_000)),
        terminals: Mutex::new(BTreeSet::new()),
        polls,
        on_client: Mutex::new(None),
    });
    let home = herd_testkit::temp_home();
    // The built-in Claude manifest with a short exit timeout (as the acceptance rig has).
    let hdir = dir.path().join("harness");
    std::fs::create_dir_all(&hdir).unwrap();
    let manifest = herd_profile::harness::builtin_text("claude")
        .expect("claude manifest")
        .replace(
            "exit = { prompt = \"/exit\" }",
            "exit = { prompt = \"/exit\" }\nexit_timeout_ms = 1000",
        );
    std::fs::write(hdir.join("claude.toml"), manifest).unwrap();
    let mut active = ActiveProfile::defaults("example");
    active.manifests = herd_profile::harness::Manifests::with_dir(&hdir).expect("manifests");
    // The example profile's typed templates: the pointer line and the nudges.
    let nudges =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../profiles/example/templates");
    active.templates = herd_profile::template::Templates::load(&nudges).expect("templates");
    assert_eq!(
        active
            .manifests
            .get("claude")
            .unwrap()
            .session
            .exit_timeout_ms,
        1000
    );
    let (profile_tx, profile) = watch::channel(Arc::new(active));
    let versions = Arc::new(SwitchProbe::default());
    versions.set("claude", disk);
    let composer = Arc::new(HookComposer::default());
    let exec = Executor::spawn(ExecDeps {
        store: store.clone(),
        clock: Arc::new(herd_store::inject::SystemClock),
        entropy: Arc::new(herd_store::inject::OsEntropy),
        home: home.home.clone(),
        herdr: access.clone(),
        profile,
        versions: versions.clone(),
        composer: composer.clone(),
        layout: Arc::new(PlanLayout),
        worktrees: Arc::new(NoWorktrees),
        herd_exe: PathBuf::from("/usr/bin/true"),
        daemon_path: None,
        timings: ExecTimings {
            readiness_poll: Duration::from_millis(20),
            turn_poll: Duration::from_millis(20),
        },
        forge: None,
    });
    Fx {
        fake,
        store,
        access,
        versions,
        composer,
        exec,
        pane,
        terminal,
        session,
        _keep: (home, dir, profile_tx),
    }
}

/// Methods that only list or describe and name no screen (as in the a8 audit).
pub const LISTING: &[&str] = &[
    "ping",
    "session.snapshot",
    "workspace.list",
    "tab.list",
    "tab.get",
    "agent.list",
    "agent.get",
    "pane.list",
    "pane.get",
    "pane.layout",
    "layout.export",
];

impl Fx {
    /// Changes the profile the executor runs on, as herdd does when the owner approves a
    /// change or a tightening applies.
    pub fn set_profile(&self, change: impl FnOnce(&mut ActiveProfile)) {
        let mut next = (**self._keep.2.borrow()).clone();
        change(&mut next);
        self._keep.2.send_replace(Arc::new(next));
    }
    /// Every request after the first `from` that writes to, or reads the screen or the
    /// processes of, `pane`: what herd may send only to an agent it started.
    pub fn touched(&self, pane: &str, from: usize) -> Vec<String> {
        self.fake.requests()[from..]
            .iter()
            .filter(|r| !LISTING.contains(&r.method.as_str()))
            .filter(|r| r.params.to_string().contains(&format!("\"{pane}\"")))
            .map(|r| format!("{} {}", r.method, r.params))
            .collect()
    }
    /// How many requests the fake has logged so far.
    pub fn mark(&self) -> usize {
        self.fake.requests().len()
    }
    /// Re-binds the row, `restored`, to the agent it is bound to now: what order 2c does
    /// after a herdd restart when the agent in the pane may be one herd did not start.
    pub async fn restore(&self) {
        let (sid, pane, t) = (
            self.session.id.clone(),
            self.pane.clone(),
            self.terminal.clone(),
        );
        self.store
            .write(Origin::herdd(), move |tx| {
                tx.end_session(&sid, herd_store::model::SessionEnd::Lost, "test")?;
                tx.bind_session(&sid, &t, &pane, true).map(drop)
            })
            .await
            .unwrap();
    }
    /// herd's agent exits and another agent starts in the same pane: the pane keeps its
    /// terminal; the new agent has `name` and `kind`.
    pub fn swap_agent(&self, name: Option<&str>, kind: &str) {
        let (p, s, name, kind) = (
            self.pane.clone(),
            screen("idle-empty"),
            name.map(str::to_string),
            kind.to_string(),
        );
        self.fake.with_model(move |m| {
            assert!(m.exit_agent(&p));
            assert!(m.add_agent(&p, name.as_deref(), &kind, AgentStatus::Idle));
            assert!(m.set_screen(&p, &s));
        });
    }
    pub fn count(&self, method: &str) -> usize {
        self.fake
            .requests()
            .iter()
            .filter(|r| r.method == method)
            .count()
    }
    pub fn prompts(&self) -> usize {
        self.count("agent.prompt")
    }
    pub fn status(&self, s: AgentStatus) {
        self.fake.set_agent_status(&self.pane, s);
    }
    pub fn screen(&self, label: &str) {
        let (p, t) = (self.pane.clone(), screen(label));
        self.fake.with_model(move |m| m.set_screen(&p, &t));
    }
    pub async fn row(&self) -> Session {
        let id = self.session.id.clone();
        self.store
            .read(move |v| v.session(&id))
            .await
            .unwrap()
            .unwrap()
    }
    /// The agent as herdr answers `agent.get` now, as a scripted reply.
    pub async fn agent_reply(&self) -> herdr_client::fake::Reply {
        let a = self.fake.client().agent_get(&self.pane).await.unwrap();
        herdr_client::fake::Reply::Result(json!({"type": "agent_info", "agent": a}))
    }
    /// Rebinds the row to a terminal of an earlier herdr lifetime (the pane id reused).
    pub async fn rebind_to(&self, terminal: &str) {
        let (sid, pane, t) = (
            self.session.id.clone(),
            self.pane.clone(),
            terminal.to_string(),
        );
        self.store
            .write(Origin::herdd(), move |tx| {
                tx.bind_session(&sid, &t, &pane, false).map(drop)
            })
            .await
            .unwrap();
    }
    /// An approved `session.close` of the row, as the owner on web stores it.
    pub async fn approved_close(&self, id: &str, force: bool) -> String {
        let (sid, cid) = (self.session.id.clone(), id.to_string());
        self.store
            .write(Origin::owner(), move |tx| {
                tx.submit_command(
                    NewCommand::new(cid, CommandKind::SessionClose, Decided::Approved)
                        .params(json!({"session": sid, "force": force}))
                        .subject(Subject::session(&sid))
                        .expires_at(now() + 60_000),
                )
                .map(drop)
            })
            .await
            .unwrap();
        id.to_string()
    }
    /// An approved `session.close` of any session id, without a subject.
    pub async fn approved_close_of(&self, id: &str, session: &str) -> String {
        let (sid, cid) = (session.to_string(), id.to_string());
        self.store
            .write(Origin::owner(), move |tx| {
                tx.submit_command(
                    NewCommand::new(cid, CommandKind::SessionClose, Decided::Approved)
                        .params(json!({"session": sid}))
                        .expires_at(now() + 60_000),
                )
                .map(drop)
            })
            .await
            .unwrap();
        id.to_string()
    }

    /// An approved act of `kind` with `params`, as the owner on web stores it, subject the
    /// row.
    pub async fn approved(
        &self,
        id: &str,
        kind: CommandKind,
        params: serde_json::Value,
        rendered: Option<&str>,
    ) -> String {
        let (sid, cid) = (self.session.id.clone(), id.to_string());
        let rendered = rendered.map(str::to_string);
        self.store
            .write(Origin::owner(), move |tx| {
                let mut new = NewCommand::new(cid, kind, Decided::Approved)
                    .params(params)
                    .subject(Subject::session(&sid))
                    .expires_at(now() + 60_000);
                new.rendered = rendered;
                tx.submit_command(new).map(drop)
            })
            .await
            .unwrap();
        id.to_string()
    }

    /// Runs the command and waits until the executor has nothing in flight.
    pub async fn run(&self, id: &str) -> Command {
        self.exec.run(id);
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.exec.settled().await;
        self.command(id).await
    }
    pub async fn command(&self, id: &str) -> Command {
        let cid = id.to_string();
        self.store
            .read(move |v| v.command(&cid))
            .await
            .unwrap()
            .unwrap()
    }
    pub async fn notices(&self) -> Vec<String> {
        let page = self
            .store
            .events(herd_store::model::EventQuery::since(herd_protocol::Since::Zero).limit(1000))
            .await
            .unwrap();
        page.events
            .into_iter()
            .filter(|e| e.kind == "notice.raised")
            .map(|e| e.payload.as_str().to_string())
            .collect()
    }
}

//! herdd's shared state.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};

use herd_profile::ActiveProfile;
use herd_protocol::types::PendingAck;
use herd_protocol::{EventKind, Home, Ms};
use herd_store::inject::{Clock, Entropy, LocalZone};
use herd_store::model::{EventDraft, Origin, Subject};
use herd_store::Store;
use tokio::sync::watch;

use crate::sys::LockFile;
use crate::{DaemonConfig, ExecutorPort, HerdrTarget, HerdrView, ObserverPort, Timings, WebOpener};

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A `pane.peek` cache key: pane, session, lines.
pub(crate) type PeekKey = (String, String, u32);

/// One-time codes (in memory only) and web sessions (wire.md section 11). The sessions are
/// kept in `state/web-sessions.json` too, by hash, so a restart signs no board tab out
/// ([`crate::web_session`]).
#[derive(Default)]
pub(crate) struct WebState {
    /// code → expires at.
    pub(crate) codes: HashMap<String, Ms>,
    /// cookie hash → (write token hash, expires at); hashes as [`crate::web_session::hash`].
    pub(crate) sessions: crate::web_session::Sessions,
}

/// Everything the listeners and tasks share.
pub struct Shared {
    pub(crate) home: Home,
    pub(crate) store: Store,
    pub(crate) clock: Arc<dyn Clock>,
    /// The owner's local time zone (schedules, the digest).
    pub(crate) zone: Arc<dyn LocalZone>,
    pub(crate) entropy: Arc<dyn Entropy>,
    pub(crate) opener: Arc<dyn WebOpener>,
    pub(crate) timings: Timings,
    pub(crate) herdr_override: Option<PathBuf>,
    pub(crate) instance_lock_dir: PathBuf,
    pub(crate) machine: String,
    pub(crate) profile_tx: watch::Sender<Arc<ActiveProfile>>,
    pub(crate) herdr_tx: watch::Sender<Option<HerdrTarget>>,
    observer: OnceLock<Arc<dyn ObserverPort>>,
    executor: OnceLock<Arc<dyn ExecutorPort>>,
    pub(crate) stopping: AtomicBool,
    web_addr: OnceLock<SocketAddr>,
    socket: PathBuf,
    pub(crate) web: Mutex<WebState>,
    lock: Mutex<Option<LockFile>>,
    pub(crate) instance_lock: Mutex<Option<(PathBuf, Option<LockFile>)>>,
    /// The content host and the store behind the Library, once the acknowledged
    /// profile names an artifacts config.
    pub(crate) content: Mutex<Option<Arc<crate::library::Content>>>,
    pub(crate) pending: Mutex<Vec<PendingAck>>,
    pub(crate) noticed: Mutex<HashSet<String>>,
    /// `pane.peek` answers by (pane, session, lines): when read, and the text.
    pub(crate) peeks: Mutex<HashMap<PeekKey, (Ms, Option<String>)>>,
    /// Held by a profile scan and by an approval of an `ack` from staging to putting its
    /// copies in place, so a scan never sees the approval half done (and files an ack for a
    /// copy that is about to be replaced).
    pub(crate) profile_lock: tokio::sync::Mutex<()>,
    /// The forge watcher (data.md section 6).
    pub(crate) forge: crate::forge::ForgeState,
    /// The digest pass's memory.
    pub(crate) digest: Mutex<crate::digest::DigestState>,
    /// The `session.idle_stuck` incidents the judge is being asked about now.
    pub(crate) judging: Mutex<HashSet<i64>>,
    /// Whether the supervisor is being woken now: one wake at a time.
    pub(crate) supervising: AtomicBool,
    /// The judge's verdicts the supervisor found, by the `session.idle_stuck` they answer,
    /// so each stretch's events are read once ([`crate::supervisor`]).
    pub(crate) verdicts: Mutex<HashMap<i64, crate::supervisor::Verdict>>,
    /// Whether notices are being given to the `[notices]` program now: one batch at a time.
    pub(crate) noticing: AtomicBool,
    /// The intake of issues handed to herd, and its adapters ([`crate::intake`]).
    pub(crate) intake: crate::intake::IntakeState,
    /// The board's open live views of terminals ([`crate::term`]).
    pub(crate) views: Mutex<crate::term::Views>,
    /// Comments on artifacts waiting for their quiet period ([`crate::comments`]).
    pub(crate) comments: Mutex<crate::comments::Bursts>,
}

impl Shared {
    pub(crate) fn new(
        cfg: &DaemonConfig,
        store: Store,
        machine: String,
        profile_tx: watch::Sender<Arc<ActiveProfile>>,
        herdr_tx: watch::Sender<Option<HerdrTarget>>,
        lock: LockFile,
    ) -> Shared {
        Shared {
            home: cfg.home.clone(),
            store,
            clock: cfg.clock.clone(),
            zone: match cfg.timings.utc_offset_override {
                Some(o) => Arc::new(herd_store::inject::FixedZone(o)),
                None => Arc::new(herd_store::inject::SystemZone),
            },
            entropy: cfg.entropy.clone(),
            opener: cfg.opener.clone(),
            timings: cfg.timings,
            herdr_override: cfg.herdr_socket_override.clone(),
            instance_lock_dir: cfg.instance_lock_dir.clone(),
            machine,
            profile_tx,
            herdr_tx,
            observer: OnceLock::new(),
            executor: OnceLock::new(),
            stopping: AtomicBool::new(false),
            web_addr: OnceLock::new(),
            socket: cfg.home.socket(),
            web: Mutex::new(WebState {
                codes: HashMap::new(),
                sessions: crate::web_session::load(&cfg.home, cfg.clock.now_ms()),
            }),
            lock: Mutex::new(Some(lock)),
            instance_lock: Mutex::new(None),
            content: Mutex::new(None),
            pending: Mutex::new(Vec::new()),
            noticed: Mutex::new(HashSet::new()),
            peeks: Mutex::new(HashMap::new()),
            profile_lock: tokio::sync::Mutex::new(()),
            forge: crate::forge::ForgeState::new(cfg.forge.clone()),
            digest: Mutex::new(crate::digest::DigestState::default()),
            judging: Mutex::new(HashSet::new()),
            supervising: AtomicBool::new(false),
            verdicts: Mutex::new(HashMap::new()),
            noticing: AtomicBool::new(false),
            intake: crate::intake::IntakeState::new(cfg.linear.clone()),
            views: Mutex::new(crate::term::Views::default()),
            comments: Mutex::new(crate::comments::Bursts::default()),
        }
    }

    pub(crate) fn set_engines(&self, o: Arc<dyn ObserverPort>, e: Arc<dyn ExecutorPort>) {
        let _ = self.observer.set(o);
        let _ = self.executor.set(e);
    }

    pub(crate) fn observer(&self) -> Option<&Arc<dyn ObserverPort>> {
        self.observer.get()
    }

    pub(crate) fn executor(&self) -> Option<&Arc<dyn ExecutorPort>> {
        self.executor.get()
    }

    pub(crate) fn herdr_view(&self) -> HerdrView {
        match self.observer() {
            Some(o) => o.herdr(),
            None => HerdrView::Off,
        }
    }

    pub(crate) fn profile(&self) -> Arc<ActiveProfile> {
        self.profile_tx.borrow().clone()
    }

    pub(crate) fn now(&self) -> Ms {
        self.clock.now_ms()
    }

    pub(crate) fn set_web_addr(&self, a: SocketAddr) {
        let _ = self.web_addr.set(a);
    }

    pub(crate) fn web_addr(&self) -> SocketAddr {
        *self
            .web_addr
            .get()
            .unwrap_or(&SocketAddr::from(([127, 0, 0, 1], 0)))
    }

    pub(crate) fn socket_path(&self) -> &Path {
        &self.socket
    }

    /// The content host and the Library's store, when an artifacts config is in use.
    pub(crate) fn content(&self) -> Option<Arc<crate::library::Content>> {
        lock(&self.content).clone()
    }

    /// `http://localhost:<web port>` while the content host serves pages.
    pub(crate) fn content_origin(&self) -> Option<String> {
        self.content()
            .map(|_| crate::library::content_origin(self.web_addr().port()))
    }

    /// `n` random bytes as lowercase hex.
    pub(crate) fn random_hex(&self, n: usize) -> String {
        let mut b = vec![0u8; n];
        self.entropy.fill(&mut b);
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// A new command id made by herdd.
    pub(crate) fn new_command_id(&self) -> String {
        let mut r = [0u8; 10];
        self.entropy.fill(&mut r);
        herd_protocol::ids::new_command_id(self.now(), r)
    }

    /// One `notice.raised`.
    pub(crate) async fn notice(&self, subject: Subject, kind: &str, text: String) {
        let kind = kind.to_string();
        let _ = self
            .store
            .write(Origin::herdd(), move |tx| {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .subject(subject)
                        .field("kind", kind)
                        .field("text", text),
                )
                .map(drop)
            })
            .await;
    }

    /// A notice raised at most once per key while herdd runs.
    pub(crate) async fn notice_once(&self, key: &str, kind: &str, text: String) {
        if lock(&self.noticed).insert(key.to_string()) {
            self.notice(Subject::none(), kind, text).await;
        }
    }

    /// Ends every held reload request of the content host.
    pub(crate) fn stop_content(&self) {
        if let Some(c) = lock(&self.content).take() {
            c.embedded.stop();
        }
    }

    pub(crate) fn release_locks(&self) {
        if let Some((_, Some(l))) = lock(&self.instance_lock).take() {
            l.release();
        }
        if let Some(l) = lock(&self.lock).take() {
            l.release();
        }
    }
}

/// `state/machine-id`, made once: 8 hex characters.
pub(crate) fn machine_id(home: &Home, entropy: &dyn Entropy) -> std::io::Result<String> {
    let path = home.machine_id_file();
    if let Ok(s) = std::fs::read_to_string(&path) {
        let s = s.trim().to_string();
        if herd_protocol::ids::machine_id(&s).is_ok() {
            return Ok(s);
        }
    }
    let mut r = [0u8; 4];
    entropy.fill(&mut r);
    let id = herd_protocol::ids::hex8(r);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{id}\n"))?;
    std::fs::rename(&tmp, &path)?;
    Ok(id)
}

//! The store handle and its threads.
//!
//! Statements block the thread that runs them, so no statement ever runs on
//! a caller's thread:
//!
//! - one writer thread owns the only read-write connection (data.md R2);
//! - a few reader threads own one read-only connection each;
//! - a backup runs on a thread of its own with a read-only connection.
//!
//! A [`Store`] is a cheap handle (`Clone`, `Send`, `Sync`). Every call
//! returns a [`Pending`], which is a `Future` and also has a blocking
//! `wait`: async code awaits it without blocking its executor, and the
//! crate needs no async runtime.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, ThreadId};

use crate::backup::{self, BackupReport, ExportReport, ImportCheck};
use crate::engine::{Conn, Durability};
use crate::error::{Error, Gap, GapReason, Result};
use crate::inject::{Clock, Entropy, OsEntropy, SystemClock};
use crate::lock::LockFile;
use crate::migrate::{self, Migrated};
use crate::model::*;
use crate::pending::{pending, Completer, Pending};
use crate::schema::{self, Counts};
use crate::tx::Tx;
use crate::view::View;

/// Which session status changes append `session.status` (this is the one switch). The row
/// is written either way; a change without an event is the exception of data.md R1 for
/// statuses wire.md section 6 does not name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusEvents {
    /// The default: into and out of `blocked`, and between `working` and resting.
    /// `idle` and `done` are one resting state, so `idle` ↔ `done` gives no event; a change
    /// between `unknown` and anything but `blocked` gives none either.
    #[default]
    BlockedAndTurns,
    /// Into and out of `blocked` only.
    BlockedOnly,
}

impl StatusEvents {
    /// Whether a change of the stored status from `from` to `to` appends `session.status`.
    pub fn emits(self, from: SessionStatus, to: SessionStatus) -> bool {
        use SessionStatus::*;
        if from == to {
            return false;
        }
        if from == Blocked || to == Blocked {
            return true;
        }
        match self {
            StatusEvents::BlockedOnly => false,
            StatusEvents::BlockedAndTurns => {
                matches!((from, to), (Working, Idle | Done) | (Idle | Done, Working))
            }
        }
    }
}

/// How to open a store.
#[derive(Clone)]
pub struct OpenOptions {
    path: PathBuf,
    machine_id: String,
    profile: String,
    durability: Durability,
    readers: usize,
    clock: Arc<dyn Clock>,
    entropy: Arc<dyn Entropy>,
    migration_backup_dir: Option<PathBuf>,
    status_events: StatusEvents,
}

impl OpenOptions {
    /// `path` is the database file (`$HERD_HOME/state/herd.db`); its
    /// directory must exist. `machine_id` is the id from
    /// `state/machine-id`; if the database carries another one, it was
    /// copied or restored by hand and a new epoch starts.
    pub fn new(
        path: impl Into<PathBuf>,
        machine_id: impl Into<String>,
        profile: impl Into<String>,
    ) -> OpenOptions {
        OpenOptions {
            path: path.into(),
            machine_id: machine_id.into(),
            profile: profile.into(),
            durability: Durability::default(),
            readers: 2,
            clock: Arc::new(SystemClock),
            entropy: Arc::new(OsEntropy),
            migration_backup_dir: None,
            status_events: StatusEvents::default(),
        }
    }

    /// Which status changes append `session.status`. Default:
    /// [`StatusEvents::BlockedAndTurns`].
    pub fn status_events(mut self, which: StatusEvents) -> OpenOptions {
        self.status_events = which;
        self
    }

    pub fn durability(mut self, durability: Durability) -> OpenOptions {
        self.durability = durability;
        self
    }

    /// Number of reader threads (at least 1; default 2).
    pub fn readers(mut self, n: usize) -> OpenOptions {
        self.readers = n.max(1);
        self
    }

    pub fn clock(mut self, clock: Arc<dyn Clock>) -> OpenOptions {
        self.clock = clock;
        self
    }

    pub fn entropy(mut self, entropy: Arc<dyn Entropy>) -> OpenOptions {
        self.entropy = entropy;
        self
    }

    /// Where the backup made before a migration goes (data.md R6). Without
    /// it a database that needs a migration is not opened.
    pub fn migration_backup_dir(mut self, dir: impl Into<PathBuf>) -> OpenOptions {
        self.migration_backup_dir = Some(dir.into());
        self
    }
}

/// What opening found and did.
#[derive(Clone, Debug)]
pub struct OpenReport {
    pub identity: Identity,
    /// The database did not exist.
    pub created: bool,
    /// A new epoch started: the database is new, or it carried another
    /// machine id.
    pub new_epoch: bool,
    pub migrated: Migrated,
    /// Commands that were `running` when the previous herdd stopped. They
    /// are `unknown` now and are never retried.
    pub became_unknown: Vec<Command>,
    /// Unexpired `approved` commands: no side effect has happened, so they
    /// go back to the executor.
    pub approved: Vec<Command>,
    pub head: Cursor,
    /// For `hello`: `store.sqlite`.
    pub capability: &'static str,
    pub engine_version: String,
}

/// Sizes and counts, read through the engine (no file is opened).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stats {
    pub size_bytes: i64,
    pub schema_version: i64,
    pub counts: Counts,
    pub oldest: Cursor,
    pub head: Cursor,
}

/// What the intent check of a command decides, inside the transaction that
/// would record intent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntentCheck {
    Go,
    /// The command waits for the owner again: `decide()` now gives less
    /// than `click`, or herd approved the command by itself at `auto` and
    /// its level is below `auto` now. `again` is that decision: its level
    /// and trace are stored with the command. A `Redecision::keep()` leaves
    /// what is stored (pause, a `[dispatch]` limit).
    BackToSuggested {
        reason: String,
        again: Redecision,
    },
    /// The kind's intent check failed.
    Refuse {
        reason: String,
    },
}

/// The result of asking to run a command.
#[derive(Debug)]
#[must_use = "a started command must be finished"]
pub enum Intent {
    /// The command is `running` and that is committed. Act now, then call
    /// `Store::finish`.
    Started(Running),
    /// Nothing was started. The command as it is now: `suggested` (paused,
    /// or sent back), `expired`, `refused`, or whatever it already was.
    NotStarted(Command),
}

/// Proof that a command's intent is committed (data.md section 7: "intent
/// is committed before acting"). The only way to get one is
/// `Store::record_intent`, after its transaction has committed; the only
/// way to end the command is to give it back to `Store::finish`.
///
/// Dropping it without finishing ends the command `unknown`: nobody can say
/// what happened, and an unknown outcome is never retried.
#[derive(Debug)]
pub struct Running {
    command: Command,
    store: Option<Store>,
}

impl Running {
    pub fn command(&self) -> &Command {
        &self.command
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(store) = self.store.take() {
            store.abandon(self.command.id.clone());
        }
    }
}

type WriteJob = Box<dyn FnOnce(&mut Writer) + Send>;
type ReadJob = Box<dyn FnOnce(&Conn, &Shared) + Send>;

enum Msg<J> {
    Run(J),
    Stop,
}

struct Shared {
    ident: Identity,
    db_path: PathBuf,
    clock: Arc<dyn Clock>,
    entropy: Arc<dyn Entropy>,
    head: AtomicI64,
    oldest: AtomicI64,
    waiters: Mutex<Waiters>,
    status_events: StatusEvents,
}

/// Who waits for an event after which seq. `closed` is set, under the same
/// lock, when the writer thread ends: from then on nobody is added, so no
/// waiter can be left in a list that nobody will ever complete.
#[derive(Default)]
struct Waiters {
    closed: bool,
    list: Vec<(i64, Completer<Cursor>)>,
}

/// Ends every wait when the writer thread ends, however it ends.
struct CloseWaiters(Arc<Shared>);

impl Drop for CloseWaiters {
    fn drop(&mut self) {
        let mut w = self.0.waiters.lock().unwrap_or_else(|e| e.into_inner());
        w.closed = true;
        // Dropping a completer answers Closed to whoever holds the other end.
        w.list.clear();
    }
}

impl Shared {
    fn publish_head(&self, head: i64) {
        self.head.store(head, Ordering::SeqCst);
        let ready: Vec<Completer<Cursor>> = {
            let mut w = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
            let mut ready = Vec::new();
            let mut i = 0;
            while i < w.list.len() {
                if w.list[i].0 < head {
                    ready.push(w.list.swap_remove(i).1);
                } else {
                    i += 1;
                }
            }
            ready
        };
        for c in ready {
            c.complete(Ok(Cursor::new(&self.ident.epoch, head)));
        }
    }
}

struct Writer {
    conn: Conn,
    shared: Arc<Shared>,
    /// Time of the newest event: transaction time never goes below it.
    last_ts: Ms,
    _lock: LockFile,
}

impl Writer {
    /// One write transaction: BEGIN IMMEDIATE, the closure, the rule
    /// checks, COMMIT. An error or a panic in the closure rolls back.
    fn run_tx<T, E: From<Error>>(
        &mut self,
        origin: Origin,
        f: impl FnOnce(&mut Tx<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let now = self.shared.clock.now_ms().max(self.last_ts);
        self.conn.begin_write()?;
        let body = (|| {
            let view = View {
                conn: &self.conn,
                ident: &self.shared.ident,
            };
            let mut tx = Tx::new(
                view,
                origin,
                now,
                &*self.shared.entropy,
                self.shared.status_events,
            )?;
            let value = match catch_unwind(AssertUnwindSafe(|| f(&mut tx))) {
                Ok(v) => v?,
                Err(p) => return Err(Error::Panicked(panic_text(p)).into()),
            };
            let events = tx.seal()?;
            Ok::<_, E>((value, events))
        })();
        match body {
            Ok((value, events)) => {
                if let Err(e) = self.conn.commit() {
                    self.conn.rollback();
                    return Err(e.into());
                }
                if events > 0 {
                    self.last_ts = now;
                    if let Ok(head) = schema::event_max_seq(&self.conn) {
                        self.shared.publish_head(head);
                    }
                }
                Ok(value)
            }
            Err(e) => {
                self.conn.rollback();
                Err(e)
            }
        }
    }
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    }
}

struct Inner {
    shared: Arc<Shared>,
    write: Sender<Msg<WriteJob>>,
    read: Sender<Msg<ReadJob>>,
    readers: usize,
    threads: Mutex<Vec<JoinHandle<()>>>,
    thread_ids: Vec<ThreadId>,
    closed: AtomicBool,
}

impl Inner {
    fn shut_down(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.write.send(Msg::Stop);
        for _ in 0..self.readers {
            let _ = self.read.send(Msg::Stop);
        }
        let me = std::thread::current().id();
        let handles = std::mem::take(&mut *self.threads.lock().unwrap_or_else(|e| e.into_inner()));
        for h in handles {
            // A handle dropped on one of the store's own threads cannot
            // wait for itself; that thread ends when its queue is empty.
            if h.thread().id() != me {
                let _ = h.join();
            }
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// herdd's store. The only code in the system that touches the database.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.inner.shared.db_path)
            .field("epoch", &self.inner.shared.ident.epoch)
            .finish()
    }
}

impl Store {
    /// Opens (or creates) the store. Blocking: call it once at startup.
    ///
    /// Takes the exclusive lock first; a second read-write open fails at
    /// once with [`Error::AlreadyOpen`] naming the holder's pid. Then
    /// migrates, settles the identity, and turns every command left
    /// `running` by a previous process into `unknown`.
    pub fn open(options: OpenOptions) -> Result<(Store, OpenReport)> {
        ids::machine_id(&options.machine_id)?;
        if options.profile.is_empty() {
            return Err(Error::invalid("profile", ""));
        }
        // The lock resolves the path (symbolic links followed) and refuses
        // a database file with a second hard link. From here on only the
        // resolved path is used.
        let lock = LockFile::acquire(&options.path)?;
        let db_path = lock.db_path().to_path_buf();
        let existed = db_path.exists();
        // Look before changing anything: a database this build must not
        // touch is refused while the connection has set nothing in it.
        let conn = Conn::open_unset(&db_path)?;
        migrate::refuse_unsupported(&conn, schema::MIGRATIONS)?;
        conn.make_live(options.durability)?;
        let migrated = migrate::migrate(
            &conn,
            schema::MIGRATIONS,
            &db_path,
            options.migration_backup_dir.as_deref(),
        )?;

        let (identity, new_epoch) = settle_identity(&conn, &options)?;
        let last_ts = {
            let head = schema::event_max_seq(&conn)?;
            schema::event_ts(&conn, head)?.unwrap_or(i64::MIN)
        };
        let shared = Arc::new(Shared {
            ident: identity.clone(),
            db_path: db_path.clone(),
            clock: options.clock.clone(),
            entropy: options.entropy.clone(),
            head: AtomicI64::new(schema::event_max_seq(&conn)?),
            oldest: AtomicI64::new(schema::event_min_seq(&conn)?),
            waiters: Mutex::new(Waiters::default()),
            status_events: options.status_events,
        });
        let mut writer = Writer {
            conn,
            shared: shared.clone(),
            last_ts,
            _lock: lock,
        };

        // Before anything else can ask: what was running is unknown now.
        let became_unknown = writer.run_tx(Origin::herdd(), |tx| tx.running_to_unknown())?;
        let now = shared.clock.now_ms();
        let approved: Vec<Command> =
            schema::commands_with_status(&writer.conn, CommandStatus::Approved)?
                .into_iter()
                .filter(|c| c.expires_at.is_some_and(|at| at > now))
                .collect();

        let mut read_conns = Vec::new();
        for _ in 0..options.readers {
            read_conns.push(Conn::open_read(&db_path)?);
        }

        let mut threads = Vec::new();
        let (write_tx, write_rx) = channel::<Msg<WriteJob>>();
        threads.push(spawn("herd-store-writer", move || {
            writer_loop(writer, write_rx)
        })?);
        let (read_tx, read_rx) = channel::<Msg<ReadJob>>();
        let read_rx = Arc::new(Mutex::new(read_rx));
        for (i, conn) in read_conns.into_iter().enumerate() {
            let rx = read_rx.clone();
            let sh = shared.clone();
            threads.push(spawn(&format!("herd-store-reader-{i}"), move || {
                reader_loop(conn, sh, rx)
            })?);
        }
        let thread_ids = threads.iter().map(|h| h.thread().id()).collect();
        let head = Cursor::new(&identity.epoch, shared.head.load(Ordering::SeqCst));
        let store = Store {
            inner: Arc::new(Inner {
                shared,
                write: write_tx,
                read: read_tx,
                readers: options.readers,
                threads: Mutex::new(threads),
                thread_ids,
                closed: AtomicBool::new(false),
            }),
        };
        Ok((
            store,
            OpenReport {
                identity,
                created: !existed,
                new_epoch,
                migrated,
                became_unknown,
                approved,
                head,
                capability: "store.sqlite",
                engine_version: Conn::engine_version(),
            },
        ))
    }

    /// Stops the threads after the work already queued, moves the log into
    /// the main file and releases the lock. Blocking. Every clone of the
    /// handle is closed by it.
    pub fn close(self) {
        self.inner.shut_down();
    }

    pub fn identity(&self) -> &Identity {
        &self.inner.shared.ident
    }

    /// The path of the database file, resolved (symbolic links followed).
    /// For messages only: never open it.
    pub fn path(&self) -> &Path {
        &self.inner.shared.db_path
    }

    /// The newest committed cursor. Cheap: no statement runs.
    pub fn head(&self) -> Cursor {
        let sh = &self.inner.shared;
        Cursor::new(&sh.ident.epoch, sh.head.load(Ordering::SeqCst))
    }

    fn on_store_thread(&self) -> bool {
        self.inner.thread_ids.contains(&std::thread::current().id())
    }

    fn send_write<T, E>(
        &self,
        job: impl FnOnce(&mut Writer) -> Result<T, E> + Send + 'static,
    ) -> Pending<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
    {
        let (done, rx) = pending::<T, E>();
        let boxed: WriteJob = Box::new(move |w| done.complete(job(w)));
        // If the thread is gone the job is dropped, and with it the
        // completer: the Pending answers Closed.
        let _ = self.inner.write.send(Msg::Run(boxed));
        rx
    }

    fn send_read<T, E>(
        &self,
        job: impl FnOnce(&Conn, &Shared) -> Result<T, E> + Send + 'static,
    ) -> Pending<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
    {
        let (done, rx) = pending::<T, E>();
        let boxed: ReadJob = Box::new(move |c, sh| done.complete(job(c, sh)));
        let _ = self.inner.read.send(Msg::Run(boxed));
        rx
    }

    // ------------------------------------------------------------------ write

    /// Runs one write transaction on the writer thread.
    ///
    /// The closure gets a [`Tx`]: the only way to change a row or append an
    /// event. If it returns `Ok` and the store's rules hold, the
    /// transaction commits and the value is delivered; the value is never
    /// delivered before the commit. If it returns `Err` or panics, nothing
    /// is written.
    ///
    /// `origin` says who is calling. herdd derives it; it is never taken
    /// from the caller.
    ///
    /// The closure runs on the writer thread and holds the write lock: do
    /// no I/O and no waiting in it.
    pub fn write<T, E, F>(&self, origin: Origin, f: F) -> Pending<T, E>
    where
        F: FnOnce(&mut Tx<'_>) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<Error> + Send + 'static,
    {
        self.send_write(move |w| w.run_tx(origin, f))
    }

    /// Asks to run an approved act command: the intent transaction of
    /// data.md section 7.
    ///
    /// In one transaction: the command must be `approved`; an expired
    /// command becomes `expired` and never runs; while herd is paused it
    /// goes back to `suggested`; then `check` runs the caller's `decide()`
    /// and the kind's intent check; only then the command becomes
    /// `running` (S5) with `cmd.started`. The caller gets
    /// [`Intent::Started`] after that transaction has committed, never
    /// before.
    pub fn record_intent<F>(&self, id: impl Into<String>, check: F) -> Pending<Intent>
    where
        F: FnOnce(&mut Tx<'_>, &Command) -> Result<IntentCheck> + Send + 'static,
    {
        let id = id.into();
        let store = self.clone();
        self.send_write(move |w| {
            let (cmd, started) = w.run_tx(Origin::herdd(), |tx| {
                let cmd = tx
                    .command(&id)?
                    .ok_or_else(|| Error::not_found("command", &id))?;
                if cmd.class() != Some(CommandClass::Act) {
                    return Err(Error::rule(format!(
                        "command {id} is a {} command: only act commands run",
                        cmd.kind
                    )));
                }
                if cmd.status != CommandStatus::Approved {
                    return Ok((cmd, false));
                }
                if cmd.expires_at.is_none_or(|at| at <= tx.now()) {
                    return Ok((tx.expire_one(&cmd)?, false));
                }
                if tx.paused()? {
                    return Ok((
                        tx.return_to_suggested(&id, "paused", Redecision::keep())?,
                        false,
                    ));
                }
                match check(tx, &cmd)? {
                    IntentCheck::Go => Ok((tx.start_command(&cmd)?, true)),
                    IntentCheck::BackToSuggested { reason, again } => {
                        Ok((tx.return_to_suggested(&id, &reason, again)?, false))
                    }
                    IntentCheck::Refuse { reason } => Ok((tx.refuse_command(&id, &reason)?, false)),
                }
            })?;
            // Committed. Only now does a Running exist.
            Ok(if started {
                Intent::Started(Running {
                    command: cmd,
                    store: Some(store),
                })
            } else {
                Intent::NotStarted(cmd)
            })
        })
    }

    /// Ends a running command with its outcome and `cmd.finished`.
    pub fn finish(&self, run: Running, outcome: Outcome) -> Pending<Command> {
        self.finish_with(run, outcome, |_, _| Ok(()))
    }

    /// As `finish`, and `also` writes what the act changed in herd's own
    /// tables (for example the session row of a `session.start`) in the
    /// same transaction.
    pub fn finish_with<F>(&self, mut run: Running, outcome: Outcome, also: F) -> Pending<Command>
    where
        F: FnOnce(&mut Tx<'_>, &Command) -> Result<()> + Send + 'static,
    {
        // Disarm: this call reports the outcome.
        run.store = None;
        let id = run.command.id.clone();
        self.send_write(move |w| {
            w.run_tx(Origin::herdd(), |tx| {
                let cmd = tx.finish_command(&id, &outcome)?;
                also(tx, &cmd)?;
                Ok(cmd)
            })
        })
    }

    fn abandon(&self, id: String) {
        // Nobody waits for the answer: the row is the record.
        drop(self.send_write(move |w| {
            w.run_tx(Origin::herdd(), |tx| {
                let running = tx
                    .command(&id)?
                    .is_some_and(|c| c.status == CommandStatus::Running);
                if running {
                    tx.finish_command(
                        &id,
                        &Outcome::Unknown {
                            reason:
                                "the executor dropped this command without reporting an outcome"
                                    .into(),
                        },
                    )?;
                }
                Ok::<(), Error>(())
            })
        }));
    }

    // ------------------------------------------------------------------- read

    /// Runs a closure on one consistent snapshot, on a reader thread.
    pub fn read<T, E, F>(&self, f: F) -> Pending<T, E>
    where
        F: FnOnce(&View<'_>) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<Error> + Send + 'static,
    {
        self.send_read(move |conn, shared| {
            conn.begin_read()?;
            let view = View {
                conn,
                ident: &shared.ident,
            };
            let out = match catch_unwind(AssertUnwindSafe(|| f(&view))) {
                Ok(v) => v,
                Err(p) => Err(Error::Panicked(panic_text(p)).into()),
            };
            conn.rollback();
            out
        })
    }

    /// Reads events after a cursor (wire.md section 6: `events.read` with
    /// `since`). A cursor from another epoch, one that points before the
    /// oldest event kept, or one past the head fails with [`Error::Gap`].
    pub fn events(&self, query: EventQuery) -> Pending<EventPage> {
        self.read(move |v| v.events(&query))
    }

    /// Reads events for a named consumer (`events.read` with `consumer`).
    /// An unknown consumer starts at the head as of this first read. With
    /// `ack` the saved cursor moves to the page's `next`; without it,
    /// nothing moves until `save_cursor`.
    pub fn consumer_events(
        &self,
        name: impl Into<String>,
        filter: EventFilter,
        limit: usize,
        ack: bool,
    ) -> Pending<EventPage> {
        let name = name.into();
        self.write(Origin::herdd(), move |tx| {
            let at = match tx.consumer(&name)? {
                Some(c) => Cursor::new(c.epoch, c.seq),
                None => {
                    let head = tx.head()?;
                    tx.save_cursor(&name, &head)?;
                    head
                }
            };
            let page = tx.events(&EventQuery {
                since: Since::Cursor(at.clone()),
                limit,
                filter,
            })?;
            if ack && page.next != at {
                tx.save_cursor(&name, &page.next)?;
            }
            Ok(page)
        })
    }

    /// Saves a consumer's cursor (`events.ack`). No event is appended.
    pub fn save_cursor(&self, name: impl Into<String>, cursor: Cursor) -> Pending<()> {
        let name = name.into();
        self.write(Origin::herdd(), move |tx| tx.save_cursor(&name, &cursor))
    }

    /// Resolves with the new head once an event after `after` is committed
    /// (at once if one already is). This is the long-poll behind `wait_ms`
    /// and the wake of `events.follow`; the caller brings the timeout
    /// (`Pending::wait_timeout`, or its runtime's).
    pub fn wait_for_events(&self, after: &Cursor) -> Pending<Cursor> {
        let sh = &self.inner.shared;
        let head = sh.head.load(Ordering::SeqCst);
        let gap = |reason| {
            Pending::ready(Err(Error::Gap(Gap {
                reason,
                oldest: Cursor::new(&sh.ident.epoch, sh.oldest.load(Ordering::SeqCst)),
                head: Cursor::new(&sh.ident.epoch, head),
            })))
        };
        if after.epoch != sh.ident.epoch {
            return gap(GapReason::EpochChanged);
        }
        if after.seq > head {
            return gap(GapReason::Ahead);
        }
        if self.inner.closed.load(Ordering::SeqCst) {
            return Pending::ready(Err(Error::Closed));
        }
        let mut waiters = sh.waiters.lock().unwrap_or_else(|e| e.into_inner());
        // Checked again under the lock. The flag above can still be false
        // when the writer thread has already ended and emptied the list;
        // a waiter added now would never be answered. The writer sets
        // `closed` under this lock before it empties the list.
        if waiters.closed {
            return Pending::ready(Err(Error::Closed));
        }
        // The head too: the writer publishes it before it takes this lock,
        // so no wake-up is lost.
        let head = sh.head.load(Ordering::SeqCst);
        if head > after.seq {
            return Pending::ready(Ok(Cursor::new(&sh.ident.epoch, head)));
        }
        waiters.list.retain(|(_, c)| !c.is_abandoned());
        let (done, rx) = pending();
        waiters.list.push((after.seq, done));
        rx
    }

    // ------------------------------------------------------------ maintenance

    /// Removes every event before `keep_from` (the primitive of data.md
    /// R1a; when to call it is a retention policy this crate does not
    /// have). Rows go from the oldest end only and the newest event always
    /// stays. Returns how many were removed.
    pub fn prune_events(&self, keep_from: Cursor) -> Pending<usize> {
        self.send_write(move |w| {
            let n = w.run_tx(Origin::herdd(), |tx| tx.prune_events(&keep_from))?;
            let oldest = schema::event_min_seq(&w.conn)?;
            w.shared.oldest.store(oldest, Ordering::SeqCst);
            Ok(n)
        })
    }

    /// Makes a backup at `dest` while the store keeps working.
    ///
    /// The copy is made by the engine as one snapshot, verified (it opens,
    /// the integrity check is `ok`, every command has its events) and only
    /// then appears under its name. An existing file is never replaced.
    pub fn backup(&self, dest: impl Into<PathBuf>) -> Pending<BackupReport> {
        let dest = dest.into();
        let db = self.inner.shared.db_path.clone();
        if self.inner.closed.load(Ordering::SeqCst) {
            return Pending::ready(Err(Error::Closed));
        }
        let (done, rx) = pending();
        let spawned = std::thread::Builder::new()
            .name("herd-store-backup".into())
            .spawn(move || done.complete(backup::backup_live(&db, &dest)));
        match spawned {
            Ok(_) => rx,
            Err(e) => Pending::ready(Err(Error::io("start the backup thread", e))),
        }
    }

    /// Writes the event log after `since` to `dest` as JSON lines.
    pub fn export_events(&self, dest: impl Into<PathBuf>, since: Since) -> Pending<ExportReport> {
        let dest = dest.into();
        self.read(move |v| backup::export_events(v, &dest, &since))
    }

    /// The import check: compares a file of exported events with this
    /// store. Nothing is written.
    pub fn check_import(&self, path: impl Into<PathBuf>) -> Pending<ImportCheck> {
        let path = path.into();
        self.read(move |v| backup::check_import(v, &path))
    }

    /// Checks the live database: the engine's integrity check and the rules
    /// every committed state keeps. Empty means sound.
    pub fn verify(&self) -> Pending<Vec<String>> {
        self.read(|v| v.problems())
    }

    pub fn stats(&self) -> Pending<Stats> {
        self.read(|v| {
            Ok(Stats {
                size_bytes: v.conn.size_bytes()?,
                schema_version: v.conn.schema_version()?,
                counts: v.counts()?,
                oldest: v.oldest()?,
                head: v.head()?,
            })
        })
    }

    /// True when called from one of the store's own threads (inside a
    /// closure). Waiting on a `Pending` there would wait for oneself.
    pub fn is_store_thread(&self) -> bool {
        self.on_store_thread()
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(f)
        .map_err(|e| Error::io(format!("start thread {name}"), e))
}

fn writer_loop(mut writer: Writer, rx: Receiver<Msg<WriteJob>>) {
    // Whoever still waits for an event learns the store is closed, also
    // when this thread ends by a panic. Declared first, so it runs last:
    // after the connection is closed and the lock released.
    let _close_waiters = CloseWaiters(writer.shared.clone());
    while let Ok(Msg::Run(job)) = rx.recv() {
        job(&mut writer);
    }
    // Stop, or every handle is gone. Leave one tidy file behind.
    let _ = writer.conn.checkpoint();
    let Writer { conn, .. } = writer;
    let _ = conn.close();
}

fn reader_loop(conn: Conn, shared: Arc<Shared>, rx: Arc<Mutex<Receiver<Msg<ReadJob>>>>) {
    loop {
        let msg = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
        match msg {
            Ok(Msg::Run(job)) => job(&conn, &shared),
            Ok(Msg::Stop) | Err(_) => break,
        }
    }
    let _ = conn.close();
}

/// Reads or creates the identity rows in `meta` (data.md section 2).
fn settle_identity(conn: &Conn, o: &OpenOptions) -> Result<(Identity, bool)> {
    let new_epoch_id = || {
        let mut r = [0u8; 4];
        o.entropy.fill(&mut r);
        ids::hex8(r)
    };
    conn.begin_write()?;
    let run = (|| {
        let stored_machine = schema::meta_get(conn, schema::META_MACHINE_ID)?;
        let stored_epoch = schema::meta_get(conn, schema::META_DB_EPOCH)?;
        let mut new_epoch = false;
        let epoch = match (stored_machine, stored_epoch) {
            (Some(m), Some(e)) if m == o.machine_id && ids::epoch(&e).is_ok() => e,
            (stored, _) => {
                // A new database, or one copied or restored from another
                // machine: the file's machine id wins and a new epoch starts.
                new_epoch = true;
                let e = new_epoch_id();
                schema::meta_set(conn, schema::META_MACHINE_ID, &o.machine_id)?;
                schema::meta_set(conn, schema::META_DB_EPOCH, &e)?;
                if stored.is_none() {
                    schema::meta_set(conn, schema::META_PROFILE, &o.profile)?;
                    schema::meta_set(conn, schema::META_CREATED_AT, &o.clock.now_ms().to_string())?;
                }
                e
            }
        };
        let profile = match schema::meta_get(conn, schema::META_PROFILE)? {
            Some(p) if p == o.profile => p,
            Some(p) => {
                return Err(Error::ProfileMismatch {
                    stored: p,
                    given: o.profile.clone(),
                })
            }
            None => {
                schema::meta_set(conn, schema::META_PROFILE, &o.profile)?;
                o.profile.clone()
            }
        };
        let created_at = schema::meta_get(conn, schema::META_CREATED_AT)?
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        // The plan that holds items of no plan always exists.
        if schema::plan_get(conn, schema::ADHOC_PLAN)?.is_none() {
            let now = o.clock.now_ms();
            schema::plan_insert(
                conn,
                &Plan {
                    id: schema::ADHOC_PLAN.to_string(),
                    title: "Ad hoc".to_string(),
                    state: PlanState::Active,
                    source_kind: SourceKind::None.as_str().to_string(),
                    source_ref: None,
                    planner_session_id: None,
                    created_at: now,
                    updated_at: now,
                },
            )?;
        }
        Ok((
            Identity {
                machine_id: o.machine_id.clone(),
                epoch,
                profile,
                created_at,
            },
            new_epoch,
        ))
    })();
    match run {
        Ok(v) => {
            conn.commit()?;
            Ok(v)
        }
        Err(e) => {
            conn.rollback();
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::error::ConstraintKind;
    use crate::inject::{CountingEntropy, ManualClock};

    fn open(dir: &Path, durability: Durability) -> Store {
        let options = OpenOptions::new(dir.join("herd.db"), "7f3a9c21", "example")
            .durability(durability)
            .clock(Arc::new(ManualClock::new(1_795_000_000_000)))
            .entropy(Arc::new(CountingEntropy::default()));
        Store::open(options).unwrap().0
    }

    /// The settings of the writer's connection, read from the connection.
    fn writer_settings(store: &Store) -> Vec<String> {
        store
            .send_write(|w| {
                [
                    "journal_mode",
                    "synchronous",
                    "foreign_keys",
                    "fullfsync",
                    "checkpoint_fullfsync",
                ]
                .iter()
                .map(|name| w.conn.setting(name))
                .collect::<Result<Vec<String>>>()
            })
            .wait()
            .unwrap()
    }

    #[test]
    fn the_live_connections_have_the_settings_of_data_md_r7() {
        // data.md R7: WAL, synchronous = FULL (2), foreign_keys = ON.
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), Durability::Fsync);
        assert_eq!(writer_settings(&store), ["wal", "2", "1", "0", "0"]);
        // Every reader: the same write-ahead log, and it cannot write.
        for _ in 0..4 {
            let reader = store
                .send_read(|c, _| {
                    Ok::<_, Error>((c.setting("journal_mode")?, c.setting("query_only")?))
                })
                .wait()
                .unwrap();
            assert_eq!(reader, ("wal".to_string(), "1".to_string()));
        }
        store.close();

        // FullFlush: the sync is a full flush of the drive, at commit and
        // at checkpoint.
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), Durability::FullFlush);
        assert_eq!(writer_settings(&store), ["wal", "2", "1", "1", "1"]);
        store.close();
    }

    #[test]
    fn the_engine_refuses_a_row_that_points_nowhere() {
        // The operations of `Tx` check references themselves and answer
        // with their own errors; this is the engine's net under them
        // (`foreign_keys = ON`), asked directly.
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), Durability::Fsync);
        let refused = store
            .send_write(|w| {
                w.conn.begin_write()?;
                let out = schema::report_insert(&w.conn, Some("demo/nowhere"), None, "x", 0);
                w.conn.rollback();
                Ok::<_, Error>(out)
            })
            .wait()
            .unwrap();
        match refused {
            Err(Error::Constraint {
                kind: ConstraintKind::ForeignKey,
                ..
            }) => {}
            other => panic!("expected a foreign-key refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_wait_asked_after_the_writer_has_ended_answers_closed() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), Durability::Fsync);
        // The moment between the two checks of `wait_for_events`: the
        // handle's flag is not set yet, the writer thread has ended and
        // emptied the list of waiters.
        drop(CloseWaiters(store.inner.shared.clone()));
        assert!(!store.inner.closed.load(Ordering::SeqCst));
        let waiting = store.wait_for_events(&store.head());
        match waiting.wait_timeout(Duration::from_secs(5)) {
            Ok(Err(Error::Closed)) => {}
            Ok(other) => panic!("expected Closed, got {other:?}"),
            Err(_) => panic!("the wait was never answered"),
        }
    }

    #[test]
    fn a_wait_that_is_pending_when_the_store_closes_answers_closed() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), Durability::Fsync);
        let waiting = store.wait_for_events(&store.head());
        store.clone().close();
        match waiting.wait_timeout(Duration::from_secs(5)) {
            Ok(Err(Error::Closed)) => {}
            Ok(other) => panic!("expected Closed, got {other:?}"),
            Err(_) => panic!("the wait was never answered"),
        }
        // And one asked after the close.
        assert!(matches!(
            store.wait_for_events(&store.head()).wait(),
            Err(Error::Closed)
        ));
    }
}

//! Shared by the integration tests: a store in a temporary directory with a
//! clock and a random source the test controls.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use herd_store::inject::{CountingEntropy, ManualClock};
use herd_store::model::*;
use herd_store::{Error, OpenOptions, OpenReport, RestoreOptions, Store};
use serde_json::json;

pub const MACHINE: &str = "7f3a9c21";
pub const T0: Ms = 1_795_000_000_000;

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub clock: Arc<ManualClock>,
    pub store: Store,
    pub report: OpenReport,
}

pub fn db_path(dir: &Path) -> PathBuf {
    dir.join("herd.db")
}

pub fn options(dir: &Path, clock: Arc<ManualClock>) -> OpenOptions {
    OpenOptions::new(db_path(dir), MACHINE, "example")
        .clock(clock)
        .entropy(Arc::new(CountingEntropy::default()))
        .migration_backup_dir(dir)
}

/// Restore options of the test instance: its machine id and profile, and
/// an epoch source that starts counting after `entropy_start`.
pub fn restore_options(entropy_start: u64) -> RestoreOptions {
    RestoreOptions::new(MACHINE, "example").entropy(Arc::new(CountingEntropy::new(entropy_start)))
}

pub fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(T0));
    let (store, report) = Store::open(options(dir.path(), clock.clone())).unwrap();
    Fixture {
        dir,
        clock,
        store,
        report,
    }
}

impl Fixture {
    /// Closes the store and opens it again on the same files.
    pub fn reopen(&mut self) {
        self.store.clone().close();
        let (store, report) = Store::open(options(self.dir.path(), self.clock.clone())).unwrap();
        self.store = store;
        self.report = report;
    }

    /// A plan `demo` with items `demo/a` (manual) and `demo/pr` (pr_merged).
    pub fn seed(&self) {
        self.store
            .write(Origin::owner(), |tx| {
                tx.create_plan(
                    NewPlan::new("demo", "Demo plan"),
                    EventDraft::new(EventKind::PlanRegistered),
                )?;
                tx.create_item(NewItem::new("demo", "a", DoneRule::Manual))?;
                let mut pr = NewItem::new("demo", "pr", DoneRule::PrMerged);
                pr.repo = Some("example-org/app".into());
                tx.create_item(pr)?;
                Ok::<(), Error>(())
            })
            .wait()
            .unwrap();
    }

    pub fn all_events(&self) -> Vec<Event> {
        let mut out = Vec::new();
        let mut since = Since::Zero;
        loop {
            let page = self
                .store
                .events(EventQuery::since(since).limit(1000))
                .wait()
                .unwrap();
            out.extend(page.events);
            if !page.more {
                return out;
            }
            since = Since::Cursor(page.next);
        }
    }

    pub fn kinds(&self) -> Vec<String> {
        self.all_events().into_iter().map(|e| e.kind).collect()
    }
}

/// An act command (`nudge.ci`) that expires an hour after `now`.
pub fn act(id: &str, decided: Decided, now: Ms) -> NewCommand {
    NewCommand::new(id, CommandKind::NudgeCi, decided)
        .params(json!({ "session": "s_x" }))
        .expires_at(now + 3_600_000)
        .level(Level::Click)
}

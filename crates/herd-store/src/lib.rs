//! herdd's store: the only code in the system that touches the database.
//!
//! - [`Store`] is the handle: cheap to clone, usable from any thread and
//!   from async code without blocking an executor.
//! - [`Store::write`] runs one write transaction and hands the closure a
//!   [`Tx`]; [`Store::read`] runs a closure on a consistent [`View`].
//! - Rows that change and the events that describe them are written in one
//!   transaction: every operation of a [`Tx`] writes both, and a
//!   transaction in which an operation failed half-way cannot commit (see
//!   `tx.rs`).
//! - Events are read by cursor (`<epoch>:<seq>`) and in no other way.
//! - The engine is an internal detail: the public API exposes operations,
//!   never SQL, and no engine type.

mod backup;
#[cfg(test)]
mod contract_check;
mod engine;
mod error;
pub mod inject;
mod lock;
mod migrate;
pub mod model;
mod pending;
mod schema;
mod store;
mod tx;
mod view;

pub use backup::{
    check_export, restore, verify_backup, BackupReport, ExportCheck, ExportReport, ImportCheck,
    RestoreOptions, RestoreReport,
};
pub use engine::Durability;
pub use error::{ConstraintKind, Error, Gap, GapReason, Result};
pub use lock::lock_path;
pub use migrate::{migration_backup_name, Migrated};
pub use pending::Pending;
pub use schema::{Counts, ADHOC_PLAN, SCHEMA_VERSION};
pub use store::{
    Intent, IntentCheck, OpenOptions, OpenReport, Running, Stats, StatusEvents, Store,
};
pub use tx::{MilestoneOpts, Tx};
pub use view::View;

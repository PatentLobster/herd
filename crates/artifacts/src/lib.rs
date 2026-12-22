//! `artifacts`: the local store and loopback server for pages and files that coding agents
//! produce. A library plus a thin binary; it depends on no herd crate and needs no daemon.
//!
//! ```no_run
//! let cfg = artifacts::Config::load(&Default::default())?;      // same lookup as the CLI
//! let store = artifacts::Store::open(&cfg)?;
//! let opts = artifacts::serve::Options { index: false, ..artifacts::serve::Options::from_config(&cfg) };
//! let server = artifacts::serve::Server::bind(&store, opts)?.spawn();
//! let made: Vec<artifacts::Made> = store.made_by(&["s_01", "0b5c"])?;
//! server.stop();
//! # Ok::<(), artifacts::Error>(())
//! ```
//!
//! The interface for other programs is `Config`, `Store`, `Key`,
//! `Made`, `Listing`, `Artifact`, `Error`, `comments::{Comment, Delivery}`,
//! `serve::{Server, Options, Running, Embedded}` and `thumbs::Thumbs`. The modules marked `#[doc(hidden)]` are public only so the binary and the
//! integration tests can reach them; they are not an interface and may change at any time.

#[doc(hidden)]
pub mod caller;
#[doc(hidden)]
pub mod check;
#[doc(hidden)]
pub mod cli;
pub mod comments;
pub mod config;
pub mod error;
#[doc(hidden)]
pub mod exec;
#[doc(hidden)]
pub mod history;
#[doc(hidden)]
pub mod log;
#[doc(hidden)]
pub mod meta;
#[doc(hidden)]
pub mod ops;
#[doc(hidden)]
pub mod output;
#[doc(hidden)]
pub mod paths;
#[doc(hidden)]
pub mod probe;
pub mod serve;
pub mod store;
pub mod thumbs;
#[doc(hidden)]
pub mod util;

pub use caller::Caller;
pub use comments::{Comment, Delivery, Thread};
pub use config::{Config, Env, LoadOptions};
pub use error::{Code, Error, Result, Warning};
pub use store::{Artifact, Key, Listing, Made, Skipped, Store};

/// Bumped only when a key of the `--json` output is removed or changes meaning.
pub const SCHEMA: u32 = 1;

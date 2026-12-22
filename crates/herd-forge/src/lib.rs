//! GitHub for herd, the forge of data.md section 6.
//!
//! - [`query`] builds the one GraphQL request of a poll: the owner's open PRs in
//!   `[forge].owners` (a search, read briefly) and the PRs of herd's items (read in full,
//!   review threads included).
//! - [`read`] turns the answer into PR facts: the snapshot data.md section 6 names, with the
//!   review threads counted by the `[review]` rules.
//! - [`revert`] tells a commit on a base branch that reverts a merged PR, from its message.
//! - [`signals`] says which incidents a snapshot holds open (CI failed, a conflict, behind
//!   after a merge, review threads that count, changes requested, merged, closed).
//! - [`gh`] runs the request through the `gh` CLI with the profile's account passed
//!   explicitly (`gh auth token --user`), never the active account.
//! - [`merge`] builds the merge act's calls: the read right before it, and its one write
//!   (add to the merge queue, or merge), which names the head the ready gate passed.
//! - [`issues`] builds the intake's calls: the search for the issues handed to herd, the read
//!   of one, and its one write, a comment with herd's status line.
//!
//! Only the merge act and the intake's status line write to GitHub, and nothing here reads
//! herd's store: herdd stores the facts and opens the incidents. Tests use a fake [`GitHub`]
//! and never the network.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod gh;
pub mod issues;
pub mod merge;
pub mod query;
pub mod read;
pub mod revert;
pub mod signals;

use std::fmt;

use serde_json::Value;

pub use gh::{find_gh, GhCli};
pub use query::{Ask, BaseRef, PrRef};
pub use read::{read, Answer, BaseCommit, PrFact, Rules};
pub use revert::reverts;
pub use signals::{episodes, Episode, PR_KINDS};

/// Why a forge call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForgeErrorKind {
    /// The `gh` program could not be run, timed out, or GitHub did not answer.
    Unavailable,
    /// No token for the account on that host (`gh auth token` failed).
    Auth,
    /// GitHub answered with errors and no data.
    Query,
}

/// A failed forge call. The message never holds a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeError {
    /// What failed.
    pub kind: ForgeErrorKind,
    /// One line for a person.
    pub message: String,
}

impl ForgeError {
    /// A new error.
    pub fn new(kind: ForgeErrorKind, message: impl Into<String>) -> ForgeError {
        ForgeError {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for ForgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ForgeError {}

/// One GraphQL call to a forge host as a given account. Blocking: herdd calls it through
/// `spawn_blocking`.
pub trait GitHub: Send + Sync + 'static {
    /// Sends `body` (`{"query": …, "variables": {…}}`) to `host` as `account` and returns the
    /// whole answer (`data`, and `errors` when GitHub listed some next to data).
    fn graphql(&self, host: &str, account: &str, body: &Value) -> Result<Value, ForgeError>;
}

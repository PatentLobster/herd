//! Test helpers for herd's crates (a dev-dependency only).
//!
//! - [`temp_home`]: a fresh `HERD_HOME` under the workspace target dir, never under `/tmp`
//!   or `$TMPDIR`, so placement rule P1a stays strict in tests.
//! - [`ProfileBuilder`]: a profile from `profiles/example/`, edited per test.
//! - [`CleanCommand`]: a child process with a cleared environment: nothing inherited, in
//!   particular never `HERDR_SOCKET_PATH` or the caller's own `HERDR_PANE_ID`.
//! - [`WebOwner`], [`SseReader`]: the owner's web channel over plain HTTP/1.1.
//! - [`LinearTwin`], [`GitHubTwin`]: twins of the outside services herd calls (Linear's
//!   GraphQL API, GitHub through `gh`), so a story runs offline.
//!
//! # Runtime rule
//!
//! [`CleanCommand::run`], [`WebOwner`] and [`SseReader`] block the calling thread. A test
//! that hosts a daemon or a `FakeHerdr` in process and calls them must use
//! `#[tokio::test(flavor = "multi_thread", worker_threads = 4)]` and run each blocking helper
//! inside `tokio::task::spawn_blocking`. On the default current-thread runtime the blocking
//! call stops the daemon's tasks and the test hangs.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod command;
mod home;
mod profile;
mod twins;
mod web;

pub use command::{CleanCommand, Output};
pub use home::{
    example_profile_dir, temp_home, test_dir, workspace_root, workspace_target_dir, TempHome,
};
pub use profile::ProfileBuilder;
pub use twins::{
    CheckRun, Checks, Comment, Commit, GitHubCall, GitHubTwin, Issue, LinearCall, LinearTwin, Pr,
    Repo, Thread,
};
pub use web::{http_request, HttpResponse, SseEvent, SseReader, WebOwner};

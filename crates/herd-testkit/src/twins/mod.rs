//! Twins of the outside services herd calls, so a story runs offline: Linear's GraphQL API
//! and GitHub through `gh`. Each is a small server on `127.0.0.1` and a free
//! port, with state a test seeds and reads back, that answers what herd sends the way the
//! real service does, refusals included. herd's own clients run unchanged against them: curl
//! for Linear, `gh` (the twin's own) for GitHub.
//!
//! A twin's methods block only for as long as a lock is held; its server runs on its own
//! threads, so a test may call them from async code.

mod github;
mod http;
mod linear;

pub use github::{
    CheckRun, Checks, Comment, Commit, GitHubCall, GitHubTwin, Issue, Pr, Repo, Thread,
};
pub use linear::{LinearCall, LinearTwin};

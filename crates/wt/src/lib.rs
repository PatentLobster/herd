//! wt: keeps git worktrees in one place, keeps parent checkouts on their default branch, and
//! gives agent harnesses a guard hook that blocks the commands that break that layout.
//!
//! Standalone: its own config file and state folder, no daemon, no socket. Other programs use
//! the command line, the exit codes, `--json` and the log file.

pub mod cli;
pub mod config;
pub mod error;
pub mod exec;
pub mod git;
pub mod glob;
pub mod guard;
pub mod inuse;
pub mod inventory;
pub mod ops;
pub mod paths;
pub mod port;
pub mod pr;
pub mod repo;
pub mod safety;
pub mod slug;
pub mod state;
pub mod warm;

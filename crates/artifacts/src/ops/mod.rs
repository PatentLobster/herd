//! One file per subcommand. Each takes a `Store` and a request and returns an `Outcome`; the
//! binary only parses arguments and prints. herdd can call the same functions.

pub mod add;
pub mod check;
pub mod config;
pub mod doctor;
pub mod integration;
pub mod ls;
pub mod new;
pub mod restore;
pub mod rm;
pub mod serve;
pub mod touch;
pub mod url;

use crate::caller::Caller;
use crate::error::Warning;
use crate::history;
use crate::store::{Key, Store};

/// Commit an artifact's folder after a change. A failure is a warning, never an
/// error: the change itself is done, and the catch-all commit will pick it up.
pub(crate) fn commit(store: &Store, key: &Key, what: &str, who: &Caller, warnings: &mut Vec<Warning>) -> bool {
    let who = crate::caller::who(who);
    let tail = if who.is_empty() { String::new() } else { format!(" ({who})") };
    let message = format!("{}: {what}{tail}", key.path());
    match history::commit(store, &[key.path()], &message) {
        Ok(done) => done,
        Err(why) => {
            warnings.push(Warning::new("git_failed", format!("not committed: {why}")));
            false
        }
    }
}

/// The warning for a publish that names no session.
pub(crate) fn note_no_session(who: &Caller, warnings: &mut Vec<Warning>) {
    if who.id.is_none() && who.herd.is_none() {
        warnings.push(Warning::new("no_session", "no session id found; recorded without one"));
    }
}

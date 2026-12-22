//! The one error type of the store. No engine type appears here.

use std::fmt;
use std::path::PathBuf;

use crate::model::Cursor;

/// Why a cursor can no longer be read from (wire.md section 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GapReason {
    /// The cursor's epoch is not the current one.
    EpochChanged,
    /// At least one event after the cursor has been pruned.
    Pruned,
    /// The cursor is past the head.
    Ahead,
}

impl GapReason {
    pub fn as_str(self) -> &'static str {
        match self {
            GapReason::EpochChanged => "epoch_changed",
            GapReason::Pruned => "pruned",
            GapReason::Ahead => "ahead",
        }
    }
}

/// The `gap` error of wire.md section 6, with the two cursors a reader needs
/// to continue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    pub reason: GapReason,
    pub oldest: Cursor,
    pub head: Cursor,
}

/// Which declared constraint the engine refused a write for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConstraintKind {
    Unique,
    Check,
    ForeignKey,
    NotNull,
    Other,
}

#[derive(Debug)]
pub enum Error {
    /// Another read-write instance holds the store. `pid` is the holder as
    /// written in the lock file (None if it could not be read).
    AlreadyOpen {
        pid: Option<u32>,
        lock_path: PathBuf,
    },
    /// The database was written by a newer build (data.md R6). Nothing was
    /// changed, migrated or backed up.
    NewerSchema {
        found: i64,
        supported: i64,
    },
    /// The database belongs to another profile.
    ProfileMismatch {
        stored: String,
        given: String,
    },
    /// The store was closed, or its thread is gone.
    Closed,
    /// A closure given to the store panicked. Its transaction was rolled back.
    Panicked(String),
    /// A value failed validation. Maps to `bad_request`.
    Invalid {
        what: &'static str,
        value: String,
    },
    /// No such row. Maps to `not_found`.
    NotFound {
        what: &'static str,
        key: String,
    },
    /// The state does not allow it. `reason` is one of the `precondition`
    /// reasons of wire.md section 10.
    Precondition {
        reason: &'static str,
        message: String,
    },
    /// The command id exists with another kind or other params.
    IdConflict {
        id: String,
    },
    /// The cursor is no longer valid.
    Gap(Gap),
    /// The transaction broke a rule of the store API (for example a row
    /// change without its event). It was rolled back. This is a bug in the
    /// caller, not a state of the data.
    Rule(String),
    /// A declared constraint refused the write.
    Constraint {
        kind: ConstraintKind,
        message: String,
    },
    /// A copy or a database failed verification.
    Verify(Vec<String>),
    /// The engine failed in another way.
    Engine {
        busy: bool,
        message: String,
    },
    Io {
        what: String,
        message: String,
    },
}

impl Error {
    /// The `error.code` of wire.md section 10 this error maps to.
    pub fn wire_code(&self) -> &'static str {
        match self {
            Error::Invalid { .. } => "bad_request",
            Error::NotFound { .. } => "not_found",
            Error::Precondition { .. } => "precondition",
            Error::IdConflict { .. } => "id_conflict",
            Error::Gap(_) => "gap",
            Error::Closed => "unavailable",
            _ => "internal",
        }
    }

    pub(crate) fn invalid(what: &'static str, value: impl Into<String>) -> Error {
        Error::Invalid {
            what,
            value: value.into(),
        }
    }

    pub(crate) fn not_found(what: &'static str, key: impl Into<String>) -> Error {
        Error::NotFound {
            what,
            key: key.into(),
        }
    }

    pub(crate) fn precondition(reason: &'static str, message: impl Into<String>) -> Error {
        Error::Precondition {
            reason,
            message: message.into(),
        }
    }

    pub(crate) fn io(what: impl Into<String>, e: std::io::Error) -> Error {
        Error::Io {
            what: what.into(),
            message: e.to_string(),
        }
    }

    pub(crate) fn rule(message: impl Into<String>) -> Error {
        Error::Rule(message.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::AlreadyOpen { pid, lock_path } => match pid {
                Some(pid) => write!(
                    f,
                    "the store is already open read-write in process {pid} (lock {})",
                    lock_path.display()
                ),
                None => write!(
                    f,
                    "the store is already open read-write in another process (lock {}, holder pid not readable)",
                    lock_path.display()
                ),
            },
            Error::NewerSchema { found, supported } => write!(
                f,
                "the database has schema version {found}, this build knows up to {supported}"
            ),
            Error::ProfileMismatch { stored, given } => write!(
                f,
                "the database belongs to profile {stored:?}, not {given:?}"
            ),
            Error::Closed => write!(f, "the store is closed"),
            Error::Panicked(m) => write!(f, "a store closure panicked: {m}"),
            Error::Invalid { what, value } => write!(f, "invalid {what}: {value:?}"),
            Error::NotFound { what, key } => write!(f, "no {what} {key}"),
            Error::Precondition { reason, message } => write!(f, "{message} ({reason})"),
            Error::IdConflict { id } => {
                write!(f, "command id {id} exists with another kind or other params")
            }
            Error::Gap(g) => write!(
                f,
                "cursor is no longer valid ({}); oldest {}, head {}",
                g.reason.as_str(),
                g.oldest,
                g.head
            ),
            Error::Rule(m) => write!(f, "store rule broken: {m}"),
            Error::Constraint { kind, message } => write!(f, "constraint {kind:?}: {message}"),
            Error::Verify(problems) => write!(f, "verification failed: {}", problems.join("; ")),
            Error::Engine { message, .. } => write!(f, "engine: {message}"),
            Error::Io { what, message } => write!(f, "{what}: {message}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<herd_protocol::ParseError> for Error {
    /// A value that failed the forms of `herd-protocol` is invalid input (`bad_request`).
    fn from(e: herd_protocol::ParseError) -> Error {
        Error::Invalid {
            what: e.what,
            value: e.value,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

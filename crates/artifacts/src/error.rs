//! Error type. Every failure carries a code that maps to one exit code.

use std::fmt;
use std::io;

/// Fine-grained error code. `as_str` is the `error.code` of the JSON envelope; `exit` is the
/// process exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    Usage,
    Config,
    NotFound,
    OutsideRoot,
    /// A symbolic link below the store root is in the way (exit 5).
    Symlink,
    /// A source of `add` is or holds a symbolic link (exit 3). Same `error.code` as `Symlink`.
    SourceSymlink,
    NameNotAllowed,
    CategoryNotAllowed,
    Conflict,
    /// `--if-match` named a version the artifact has moved past (exit 7).
    Stale,
    Locked,
    TooLarge,
    NotRegular,
    /// Two sources of `add` would land on one file (exit 3).
    NameClash,
    PortInUse,
    Permission,
    Io,
    GitFailed,
    NoBrowser,
    ServerDown,
    Unverified,
}

impl Code {
    pub fn exit(self) -> i32 {
        match self {
            Code::Io | Code::GitFailed | Code::NoBrowser | Code::ServerDown | Code::Permission => 1,
            Code::Usage => 2,
            Code::SourceSymlink | Code::TooLarge | Code::NotRegular | Code::NameClash => 3,
            Code::PortInUse => 4,
            Code::OutsideRoot | Code::Symlink => 5,
            Code::NotFound => 6,
            Code::NameNotAllowed | Code::CategoryNotAllowed | Code::Conflict | Code::Stale | Code::Locked => 7,
            Code::Config => 8,
            Code::Unverified => 9,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Code::Usage => "usage",
            Code::Config => "config",
            Code::NotFound => "not_found",
            Code::OutsideRoot => "outside_root",
            Code::Symlink | Code::SourceSymlink => "symlink",
            Code::NameNotAllowed => "name_not_allowed",
            Code::CategoryNotAllowed => "category_not_allowed",
            Code::Conflict => "conflict",
            Code::Stale => "stale",
            Code::Locked => "locked",
            Code::TooLarge => "too_large",
            Code::NotRegular => "not_regular",
            Code::NameClash => "name_clash",
            Code::PortInUse => "port_in_use",
            Code::Permission => "permission",
            Code::Io => "io",
            Code::GitFailed => "git_failed",
            Code::NoBrowser => "no_browser",
            Code::ServerDown => "server_down",
            Code::Unverified => "unverified",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Error {
    pub code: Code,
    pub message: String,
    pub hint: Option<String>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Error { code, message: message.into(), hint: None }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Error::new(Code::Usage, message)
    }

    pub fn config(message: impl Into<String>) -> Self {
        Error::new(Code::Config, message)
    }

    /// An operating system failure. A refused write becomes `permission`, with the hint for an
    /// agent whose harness sandbox forbids writing under the store.
    pub fn io(what: impl fmt::Display, err: &io::Error) -> Self {
        let denied = err.kind() == io::ErrorKind::PermissionDenied
            || matches!(err.raw_os_error(), Some(libc::EPERM) | Some(libc::EROFS));
        if denied {
            Error::new(Code::Permission, format!("{what}: {err}"))
                .hint("the operating system refused the write; run the command outside the harness sandbox")
        } else {
            Error::new(Code::Io, format!("{what}: {err}"))
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// Something the caller should know that did not stop the command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub code: &'static str,
    pub message: String,
}

impl Warning {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Warning { code, message: message.into() }
    }
}

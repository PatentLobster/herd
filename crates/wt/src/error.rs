//! Error type. Every failure carries a code that maps to one exit code.

use std::fmt;

/// Fine-grained error code. `as_str` is the `error.code` of the JSON envelope; `exit` is the
/// process exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    Failed,
    GitFailed,
    Usage,
    Unsaved,
    Submodules,
    InUse,
    Locked,
    OutsideRoots,
    NotFound,
    Ambiguous,
    Conflict,
    ProtectedBranch,
    NameNotAllowed,
    Config,
    Unverified,
}

impl Code {
    pub fn exit(self) -> i32 {
        match self {
            Code::Failed | Code::GitFailed => 1,
            Code::Usage => 2,
            Code::Unsaved | Code::Submodules => 3,
            Code::InUse | Code::Locked => 4,
            Code::OutsideRoots => 5,
            Code::NotFound => 6,
            Code::Ambiguous | Code::Conflict | Code::ProtectedBranch | Code::NameNotAllowed => 7,
            Code::Config => 8,
            Code::Unverified => 9,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Code::Failed => "failed",
            Code::GitFailed => "git_failed",
            Code::Usage => "usage",
            Code::Unsaved => "unsaved",
            Code::Submodules => "submodules",
            Code::InUse => "in_use",
            Code::Locked => "locked",
            Code::OutsideRoots => "outside_roots",
            Code::NotFound => "not_found",
            Code::Ambiguous => "ambiguous",
            Code::Conflict => "conflict",
            Code::ProtectedBranch => "protected_branch",
            Code::NameNotAllowed => "name_not_allowed",
            Code::Config => "config",
            Code::Unverified => "unverified",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Error {
    pub code: Code,
    pub message: String,
    pub hint: Option<String>,
    /// Extra structured fields for the JSON envelope (for example `holders`). Boxed so the
    /// error stays small.
    pub details: Option<Box<serde_json::Map<String, serde_json::Value>>>,
}

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Error {
            code,
            message: message.into(),
            hint: None,
            details: None,
        }
    }

    /// Attach one structured field that `--json` shows inside `error`.
    pub fn detail(mut self, key: &str, value: serde_json::Value) -> Self {
        self.details
            .get_or_insert_with(Default::default)
            .insert(key.to_string(), value);
        self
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
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_follow_the_design_table() {
        assert_eq!(Code::Failed.exit(), 1);
        assert_eq!(Code::Usage.exit(), 2);
        assert_eq!(Code::Unsaved.exit(), 3);
        assert_eq!(Code::Locked.exit(), 4);
        assert_eq!(Code::OutsideRoots.exit(), 5);
        assert_eq!(Code::NotFound.exit(), 6);
        assert_eq!(Code::ProtectedBranch.exit(), 7);
        assert_eq!(Code::Config.exit(), 8);
        assert_eq!(Code::Unverified.exit(), 9);
    }
}

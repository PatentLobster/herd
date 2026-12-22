//! Decides from one pane read whether an agent's composer is empty, so that herd may type.
//!
//! herd types into an agent's pane only when a fresh screen read proves the agent is resting
//! with an empty composer (harness.md section 5, rule T2). A typed Enter at the wrong moment
//! approves a plan, accepts a trust dialog or approves a tool call, so every doubt is "do not
//! type": an unknown version, an empty read, the wrong read kind, a layout the patterns do not
//! know and a pattern that does not compile all give a verdict other than [`Verdict::Empty`].
//!
//! The patterns are data ([`PatternSet`]) that a harness manifest can carry. The crate also
//! ships the tested sets ([`builtin`]), one per harness and tested version: Claude Code 2.1.325
//! and 2.1.330 (the same patterns) and 2.1.351, Codex 0.154.0, Pi 1.6.1 and Cursor's
//! `cursor-agent` 2026.09.02-c22c1a3.
//!
//! ```
//! use herd_composer::{check_claude, Read, ReadKind, Verdict};
//!
//! let rule = "\x1b[0m\x1b[38;2;136;136;136m────────────────\x1b[0m";
//! let screen = format!("{rule}\n❯\u{a0}\n{rule}\n  \x1b[2m? for shortcuts\x1b[0m\n");
//! let verdict = check_claude("2.1.325", &Read::new(ReadKind::VisibleAnsi, &screen));
//! assert_eq!(verdict, Verdict::Empty { known_gap: Some(herd_composer::KnownGap::WhitespaceOnlyDraft) });
//!
//! // Any other version has no tested pattern.
//! assert!(!check_claude("2.1.326", &Read::new(ReadKind::VisibleAnsi, &screen)).is_empty());
//! // Plain text handed in as the ANSI read is refused.
//! let plain = herd_composer::strip_sgr(&screen).into_owned();
//! assert!(!check_claude("2.1.325", &Read::new(ReadKind::VisibleAnsi, &plain)).is_empty());
//! ```
//!
//! Beside the composer check: [`start_dialog`] says whether a screen is a harness's start-up
//! trust dialog (keyed by exact version, `None` when in doubt), [`knows`] whether a built-in
//! set exists for a version, and the `samples` feature embeds a few capture screens per label
//! for other crates' tests.
//!
//! What the crate does not decide: the time between the read and the typing (a dialog or a
//! notice-started turn can open in between, and herdr keeps the previous `done` for about a
//! second after a prompt), whether herdr's status is resting when the caller does not pass it
//! (only Codex's set requires it; a status that is passed is always honoured), and whether the
//! session is bound and live. Those are rules T1, T3 to T9 of harness.md section 5.

mod boxmatch;
mod builtin;
mod engine;
mod model;
#[cfg(feature = "samples")]
pub mod samples;
mod start;

use std::fmt;
use std::sync::OnceLock;

pub use builtin::{builtin, builtin_sets};
pub use engine::{strip_sgr, CompiledSet, Explain};
pub use model::{
    BoxPattern, Check, KnownGap, Matcher, PatternSet, ReadKind, ReadRules, Reason, ReasonRule,
    View, DEFAULT_RESTING_STATUS,
};
pub use start::{start_dialog, StartDialog};

/// One pane read, said which read it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read<'a> {
    pub kind: ReadKind,
    pub text: &'a str,
    /// herdr's agent status (`idle`, `done`, `working`, `blocked`, ...) read by the executor
    /// immediately before this screen read. A status that is given is always honoured: any
    /// status but a resting one (`idle` or `done`, or the set's `resting_status`) is `NotEmpty`.
    /// Sets with `resting_status` (Codex) require it: a missing status is
    /// [`Unsupported::StatusRequired`]. For the other sets it may be left out.
    pub herdr_status: Option<&'a str>,
}

impl<'a> Read<'a> {
    pub fn new(kind: ReadKind, text: &'a str) -> Read<'a> {
        Read {
            kind,
            text,
            herdr_status: None,
        }
    }

    pub fn with_status(self, status: &'a str) -> Read<'a> {
        Read {
            herdr_status: Some(status),
            ..self
        }
    }
}

/// The answer. Only `Empty` allows typing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The composer is empty (or shows only a dim hint, on a read that can tell) and nothing
    /// else is on screen. `known_gap` names what this read cannot tell apart from empty.
    Empty { known_gap: Option<KnownGap> },
    /// Something is in the way.
    NotEmpty(Reason),
    /// No tested pattern applies to this input.
    Unsupported(Unsupported),
}

impl Verdict {
    /// True for every [`Verdict::Empty`], **including** one with a [`KnownGap`]: a screen this
    /// read cannot tell from empty (for example a composer of only spaces) passes. Call
    /// [`Verdict::is_empty_strict`] or look at [`Verdict::known_gap`] to see or refuse it.
    pub fn is_empty(&self) -> bool {
        matches!(self, Verdict::Empty { .. })
    }

    /// True only for [`Verdict::Empty`] without a known gap. Note that every `Empty` verdict of
    /// the built-in Claude and Pi sets carries [`KnownGap::WhitespaceOnlyDraft`], so with those
    /// sets this is never true; it is for callers that want no gap at all.
    pub fn is_empty_strict(&self) -> bool {
        matches!(self, Verdict::Empty { known_gap: None })
    }

    /// The gap an `Empty` verdict carries, if any.
    pub fn known_gap(&self) -> Option<KnownGap> {
        match self {
            Verdict::Empty { known_gap } => *known_gap,
            _ => None,
        }
    }
}

/// Why no tested pattern applies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unsupported {
    /// The harness id is not one the crate has built-in patterns for.
    UnknownHarness(String),
    /// No pattern set was tested on this harness version.
    UntestedVersion { harness: String, version: String },
    /// The set has no tested patterns for this read kind.
    ReadKind {
        read: ReadKind,
        tested: Vec<ReadKind>,
    },
    /// The set needs herdr's status with the read and none was given.
    StatusRequired,
    /// A `visible_ansi` read without a single SGR sequence: a plain read (or `--source
    /// detection --format ansi`, which has no attributes) handed in as the ANSI read.
    NotAnsi,
    /// A pattern of the set did not compile, or the set is malformed.
    BadPattern(PatternError),
}

/// A pattern that did not compile, or a malformed set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternError {
    /// Which check (or read kind) it is.
    pub check: String,
    pub message: String,
}

impl fmt::Display for PatternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pattern {}: {}", self.check, self.message)
    }
}

impl std::error::Error for PatternError {}

/// The harness dialects with built-in patterns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Harness {
    ClaudeCode,
    Codex,
    Pi,
    Cursor,
}

impl Harness {
    /// The manifest `id`.
    pub fn id(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "claude",
            Harness::Codex => "codex",
            Harness::Pi => "pi",
            Harness::Cursor => "cursor",
        }
    }

    pub fn from_id(id: &str) -> Option<Harness> {
        match id {
            "claude" => Some(Harness::ClaudeCode),
            "codex" => Some(Harness::Codex),
            "pi" => Some(Harness::Pi),
            "cursor" => Some(Harness::Cursor),
            _ => None,
        }
    }

    /// The built-in set of this dialect for a version, compared exactly (surrounding
    /// whitespace ignored), compiled once.
    fn compiled(self, version: &str) -> Option<&'static CompiledSet> {
        static SETS: OnceLock<Vec<CompiledSet>> = OnceLock::new();
        let sets = SETS.get_or_init(|| {
            builtin_sets()
                .iter()
                .map(|s| CompiledSet::new(s).expect("built-in patterns compile (tested)"))
                .collect()
        });
        let version = version.trim();
        sets.iter()
            .find(|s| s.harness() == self.id() && s.version() == version)
    }

    /// The verdict with the built-in set of `version`; `Unsupported` without one.
    fn check_version(self, version: &str, read: &Read<'_>) -> Verdict {
        match self.compiled(version) {
            Some(set) => set.check(read),
            None => Verdict::Unsupported(Unsupported::UntestedVersion {
                harness: self.id().to_string(),
                version: version.to_string(),
            }),
        }
    }
}

/// Claude Code with the built-in patterns (tested: 2.1.325 and 2.1.330, with the same
/// patterns, and 2.1.351). Reads: `visible_ansi` (the prototype `P_ANSI`, the contract's
/// `composer_read`) and `detection` (`P_TEXT`); on both, `BUSY` and a dialog below the composer
/// must not match. `visible` (plain) is `Unsupported`: the contract reads `visible_ansi`, and
/// only 2.1.330's and 2.1.351's captures have a plain visible read.
pub fn check_claude(version: &str, read: &Read<'_>) -> Verdict {
    Harness::ClaudeCode.check_version(version, read)
}

/// Codex with the built-in patterns (tested: 0.154.0). Read: `visible_ansi` only, with herdr's
/// status, which must be `idle` or `done`.
pub fn check_codex(version: &str, read: &Read<'_>) -> Verdict {
    Harness::Codex.check_version(version, read)
}

/// Pi with the built-in patterns (tested: 1.6.1). Reads: `visible_ansi` (the contract's
/// `composer_read`) and `detection`. Use `detection` only when `visible_ansi` is not
/// available: its known gap is wider (it accepts a spaces-only draft wherever the cursor is;
/// `visible_ansi` only when the cursor was moved to column 0).
pub fn check_pi(version: &str, read: &Read<'_>) -> Verdict {
    Harness::Pi.check_version(version, read)
}

/// Cursor's `cursor-agent` with the built-in patterns (tested: 2026.09.02-c22c1a3, the whole
/// version string including the build hash). Read: `visible_ansi` only, with herdr's status,
/// which must be `idle` or `done`: the plain reads cannot tell a draft that repeats the
/// placeholder from the dim placeholder itself.
pub fn check_cursor(version: &str, read: &Read<'_>) -> Verdict {
    Harness::Cursor.check_version(version, read)
}

/// Dispatches on a manifest id with the built-in patterns. An unknown id is `Unsupported`.
pub fn check_builtin(harness: &str, version: &str, read: &Read<'_>) -> Verdict {
    match Harness::from_id(harness) {
        Some(h) => h.check_version(version, read),
        None => Verdict::Unsupported(Unsupported::UnknownHarness(harness.to_string())),
    }
}

/// True when a built-in composer set exists for this manifest id and exact version (surrounding
/// whitespace ignored), that is when [`check_builtin`] can give a verdict other than
/// `Unsupported(UnknownHarness | UntestedVersion)`.
pub fn knows(harness: &str, version: &str) -> bool {
    Harness::from_id(harness).is_some_and(|h| h.compiled(version).is_some())
}

/// Checks with patterns a manifest carries. The set must be for `harness` and `version`, and
/// every pattern in it must compile; otherwise the verdict is `Unsupported`. Compiles on every
/// call: for repeated checks build a [`CompiledSet`] once.
pub fn check_with(set: &PatternSet, harness: &str, version: &str, read: &Read<'_>) -> Verdict {
    if set.harness != harness || set.version != version.trim() {
        return Verdict::Unsupported(Unsupported::UntestedVersion {
            harness: harness.to_string(),
            version: version.to_string(),
        });
    }
    match CompiledSet::new(set) {
        Ok(c) => c.check(read),
        Err(e) => Verdict::Unsupported(Unsupported::BadPattern(e)),
    }
}

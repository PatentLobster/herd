//! The pattern data. Everything here is plain data that a harness manifest can carry: a new
//! harness version ships new patterns without new code.

#[cfg(feature = "serde")]
use serde::Deserialize;

/// Which pane read a text is.
///
/// These are the three reads `herdr pane read` gives: `--source visible --format ansi`,
/// `--source visible` and `--source detection`. The manifest spells them `visible_ansi`,
/// `visible` and `detection` (harness.md section 2, `composer_read`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ReadKind {
    /// `pane read --source visible --format ansi`: the visible screen with SGR codes. A text
    /// given as this read that holds no SGR sequence at all is refused
    /// ([`crate::Unsupported::NotAnsi`]): it is a plain read, or `--source detection --format
    /// ansi` (which carries no attributes), and on plain text the colour that tells a running
    /// turn apart is missing.
    VisibleAnsi,
    /// `pane read --source visible`: the visible screen as plain text.
    Visible,
    /// `pane read --source detection`: the plain text herdr's own detection reads.
    Detection,
}

impl ReadKind {
    /// The manifest spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            ReadKind::VisibleAnsi => "visible_ansi",
            ReadKind::Visible => "visible",
            ReadKind::Detection => "detection",
        }
    }

    /// Parses the manifest spelling. Anything else is `None`.
    pub fn parse(s: &str) -> Option<ReadKind> {
        match s {
            "visible_ansi" => Some(ReadKind::VisibleAnsi),
            "visible" => Some(ReadKind::Visible),
            "detection" => Some(ReadKind::Detection),
            _ => None,
        }
    }
}

/// Why a composer is not empty. Only a diagnosis for the board and the logs: every reason means
/// the same thing for typing, which is "do not type".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Reason {
    /// The composer holds text that was not sent (or, on a plain read, a hint that plain text
    /// cannot tell from typed text).
    UnsentText,
    /// A dialog, permission prompt or trust question is on screen, or herdr says `blocked`.
    Dialog,
    /// A turn is running: a busy pattern matched, or herdr says `working`.
    Busy,
    /// A completion or command menu is open over the composer.
    Menu,
    /// The screen is not a layout the patterns know.
    UnknownLayout,
}

/// An acceptance the tested patterns cannot avoid on a given read, named so that callers and
/// tests can see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum KnownGap {
    /// A composer that holds only spaces reads exactly like an empty one, so it is accepted as
    /// empty. Typing then sends the spaces in front of the typed line.
    WhitespaceOnlyDraft,
}

/// Which form of the read a check runs on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum View {
    /// The read as given (after CRLF became LF).
    #[default]
    AsRead,
    /// The read with every SGR sequence (`ESC [ digits/semicolons m`) removed. On a plain read
    /// this changes nothing.
    NoSgr,
}

/// A three-line box (top rule, composer line, bottom rule) followed by a short footer that
/// runs to the end of the screen. It expresses patterns that need look-ahead and `\Z`, which
/// the Rust `regex` crate does not have, as line-by-line regexes.
///
/// It matches when some line `i` satisfies all of:
/// * `top` matches line `i`;
/// * `line` matches line `i + 1` (write it with `^` and `$` to mean the whole line);
/// * `bottom` matches at the start of line `i + 2`; call the rest of that line after the match
///   `R` (the leftmost-first, greedy match decides where `R` starts);
/// * if `R` is not empty, `R` and every later line are whitespace only;
/// * if `R` is empty, at most `footer_max` lines follow before the screen is whitespace to its
///   end, and none of those footer lines matches `footer_forbid`.
///
/// Each regex runs on a single line without its newline.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Deserialize), serde(deny_unknown_fields))]
pub struct BoxPattern {
    pub top: String,
    pub line: String,
    pub bottom: String,
    pub footer_max: usize,
    pub footer_forbid: String,
}

/// How a check looks at the text.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Matcher {
    /// A Rust `regex` searched anywhere in the text: no look-around, `\z` for the end.
    Regex(String),
    /// A [`BoxPattern`].
    Box(BoxPattern),
}

/// One named pattern applied to one view of the read.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Deserialize), serde(deny_unknown_fields))]
pub struct Check {
    /// A short name for logs and for `explain` (for example `P_ANSI`).
    #[cfg_attr(feature = "serde", serde(default))]
    pub name: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub on: View,
    pub matcher: Matcher,
}

/// A check paired with a reason. In [`ReadRules::busy`] it is a must-not-match check and the
/// reason is the verdict's when it matches; in [`ReadRules::reasons`] it only names a reason.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Deserialize), serde(deny_unknown_fields))]
pub struct ReasonRule {
    pub reason: Reason,
    pub check: Check,
}

/// The checks for one read kind.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Deserialize), serde(deny_unknown_fields))]
pub struct ReadRules {
    pub read: ReadKind,
    /// Every one of these must match (manifest `composer_empty`). A rule set without one is
    /// refused when it is compiled: it would accept every screen.
    pub empty: Vec<Check>,
    /// None of these may match (manifest `composer_busy`). When one does, the verdict is
    /// `NotEmpty` with its reason (the first in list order that matched).
    #[cfg_attr(feature = "serde", serde(default))]
    pub busy: Vec<ReasonRule>,
    /// Reported with an `Empty` verdict on this read.
    #[cfg_attr(feature = "serde", serde(default))]
    pub known_gap: Option<KnownGap>,
    /// Diagnosis only; never changes whether the verdict is `Empty`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub reasons: Vec<ReasonRule>,
}

/// The herdr statuses that count as resting for a set whose `resting_status` is empty.
pub const DEFAULT_RESTING_STATUS: [&str; 2] = ["idle", "done"];

/// The patterns for one harness version.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Deserialize), serde(deny_unknown_fields))]
pub struct PatternSet {
    /// The manifest `id` (`claude`, `codex`, `pi`).
    pub harness: String,
    /// The one harness version these patterns were tested on, compared exactly.
    pub version: String,
    /// When not empty, the herdr status read just before the check is required and must be one
    /// of these; a missing status is then `Unsupported`. When empty, the status is optional, but
    /// a status that is given must still be `idle` or `done` ([`DEFAULT_RESTING_STATUS`]):
    /// a given status is always honoured.
    #[cfg_attr(feature = "serde", serde(default))]
    pub resting_status: Vec<String>,
    pub reads: Vec<ReadRules>,
}

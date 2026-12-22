//! Start dialogs: is this screen a harness's start-up trust dialog?
//!
//! After a start that did not become ready, herdd reads the pane once and asks this module
//! whether the screen is the harness's trust dialog. The answer only names the screen for the
//! board and the command's failure reason; nothing is ever typed or sent to a start dialog
//! (harness.md section 5, T9). The patterns are keyed by exact harness version, like the
//! composer sets, and fail closed: an unknown harness, an untested version or a read kind
//! without a tested pattern gives `None`, and the caller treats the screen as an unknown dialog.
//!
//! The patterns run on the read with CRLF turned into LF and every SGR sequence removed, so
//! they look at the text only. They are anchored at the end of the screen: the dialog is the
//! last thing drawn, so the same words quoted in a transcript above a composer do not match.

use std::sync::OnceLock;

use regex::Regex;

use crate::engine::strip_sgr;
use crate::model::ReadKind;
use crate::Read;

/// A start-up dialog a harness can show before its first composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StartDialog {
    /// The harness asks whether the folder is trusted. Answering it is the owner's act.
    Trust,
}

/// Claude Code 2.1.325 and 2.1.330: the trust dialog's selection box (either entry may carry the
/// `❯` cursor), a blank line or none, then its key hint, then the end of the screen. Captured at
/// 120x40, 119x40 and 57x38 (2.1.325) and at 120x40 and 57x38 (2.1.330), both selections, on
/// the ANSI and the detection read; 2.1.330 draws the dialog as 2.1.325 does.
const CLAUDE_TRUST: &str = r"(?m)^[ \t]*(?:❯[ \xa0])?[ \t]*No, exit[ \t]*\n[ \t]*(?:❯[ \xa0])?[ \t]*Yes, I trust this folder[ \t]*\n(?:[ \t]*\n)*[ \t]*Enter to confirm · Esc to cancel\s*\z";

/// Claude Code 2.1.351: the same selection box, but the key hint is in lower case ("enter to
/// confirm · esc to cancel"). Captured at 120x40 and 57x38, both selections, on the ANSI and the
/// detection read. The text above the box changed too (a line about files that run code); the
/// pattern does not look at it.
const CLAUDE_TRUST_2_1_351: &str = r"(?m)^[ \t]*(?:❯[ \xa0])?[ \t]*No, exit[ \t]*\n[ \t]*(?:❯[ \xa0])?[ \t]*Yes, I trust this folder[ \t]*\n(?:[ \t]*\n)*[ \t]*enter to confirm · esc to cancel\s*\z";

/// Codex 0.154.0: the trust question, then (after any lines: the question wraps, and a note
/// may follow) the two numbered choices (either may carry the `›` cursor), then the key hint,
/// then the end of the screen.
const CODEX_TRUST: &str = r"(?m)^[ \t]*Do you trust the contents of this directory\?[^\n]*\n(?:[^\n]*\n)*?[ \t]*(?:› )?[ \t]*1\. Yes, continue[ \t]*\n[ \t]*(?:› )?[ \t]*2\. No, quit[ \t]*\n(?:[ \t]*\n)*[ \t]*Press enter to continue\s*\z";

/// The start-dialog patterns of one harness version.
struct DialogSet {
    harness: &'static str,
    version: &'static str,
    /// The read kinds the patterns were tested on; any other kind gives `None`.
    reads: &'static [ReadKind],
    patterns: &'static [(StartDialog, &'static str)],
}

/// Pi 1.6.1 has no entry: herd starts it with the flags that skip its trust dialog
/// (harness.md section 6), and no capture of that dialog exists.
const SETS: &[DialogSet] = &[
    DialogSet {
        harness: "claude",
        version: "2.1.325",
        // as the composer set: no plain visible read of 2.1.325 was ever captured
        reads: &[ReadKind::VisibleAnsi, ReadKind::Detection],
        patterns: &[(StartDialog::Trust, CLAUDE_TRUST)],
    },
    DialogSet {
        harness: "claude",
        version: "2.1.330",
        // as the composer set, which does not offer the plain visible read either
        reads: &[ReadKind::VisibleAnsi, ReadKind::Detection],
        patterns: &[(StartDialog::Trust, CLAUDE_TRUST)],
    },
    DialogSet {
        harness: "claude",
        version: "2.1.351",
        // as the composer set, which does not offer the plain visible read either
        reads: &[ReadKind::VisibleAnsi, ReadKind::Detection],
        patterns: &[(StartDialog::Trust, CLAUDE_TRUST_2_1_351)],
    },
    DialogSet {
        harness: "codex",
        version: "0.154.0",
        // The dialog was captured on the plain visible and the detection read. The executor
        // reads `visible_ansi`; the patterns run on the SGR-stripped text, which equals the
        // visible read line for line on every Codex capture that has both (tested).
        reads: &[
            ReadKind::VisibleAnsi,
            ReadKind::Visible,
            ReadKind::Detection,
        ],
        patterns: &[(StartDialog::Trust, CODEX_TRUST)],
    },
];

fn compiled() -> &'static [Vec<(StartDialog, Regex)>] {
    static COMPILED: OnceLock<Vec<Vec<(StartDialog, Regex)>>> = OnceLock::new();
    COMPILED.get_or_init(|| {
        SETS.iter()
            .map(|s| {
                s.patterns
                    .iter()
                    .map(|(d, src)| {
                        (
                            *d,
                            Regex::new(src).expect("start-dialog patterns compile (tested)"),
                        )
                    })
                    .collect()
            })
            .collect()
    })
}

fn find(harness: &str, version: &str) -> Option<usize> {
    let version = version.trim();
    SETS.iter()
        .position(|s| s.harness == harness && s.version == version)
}

/// Is this screen the harness's start-up dialog? `None` for any other screen, and for an
/// unknown harness, an untested version (compared exactly, surrounding whitespace ignored) or
/// a read kind without a tested pattern. herdr's status in the read is not looked at.
pub fn start_dialog(harness: &str, version: &str, read: &Read<'_>) -> Option<StartDialog> {
    let i = find(harness, version)?;
    if !SETS[i].reads.contains(&read.kind) {
        return None;
    }
    let text = read.text.replace("\r\n", "\n");
    let text = strip_sgr(&text);
    compiled()[i]
        .iter()
        .find(|(_, re)| re.is_match(&text))
        .map(|(d, _)| *d)
}

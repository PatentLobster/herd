//! The tested pattern sets, as data: one per harness and tested version (Claude Code has three:
//! 2.1.325 and 2.1.330 with the same patterns, 2.1.351 with two checks changed). Each `empty`
//! pattern is a port of the prototype named in its comment. The `busy` (must-not-match)
//! patterns are ports too, except those marked "added by this crate": they only make a verdict
//! stricter, never turn one into `Empty`, and match no capture judged empty. The reason rules are this crate's own and only name the reason for a
//! verdict that is already "not empty".

use crate::model::{
    BoxPattern, Check, KnownGap, Matcher, PatternSet, ReadKind, ReadRules, Reason, ReasonRule, View,
};

fn regex(name: &str, on: View, src: &str) -> Check {
    Check {
        name: name.to_string(),
        on,
        matcher: Matcher::Regex(src.to_string()),
    }
}

fn reason(reason: Reason, on: View, src: &str) -> ReasonRule {
    ReasonRule {
        reason,
        check: regex(&format!("{reason:?}"), on, src),
    }
}

// ------------------------------------------------------------------------------------------
// Claude Code 2.1.325, 2.1.330 and 2.1.351.
// Prototype: tests/prototypes/claude_composer_check.py.
//
// 2.1.330 has the same patterns: every capture of the 29 Nov run
// (`tests/fixtures/claude-2.1.330.jsonl`) gets the verdict its state
// says with the 2.1.325 set, and no capture showed a reason to change one
// (`tests/claude_2_1_330.rs`).
//
// 2.1.351 keeps the composer box, the hint and `BUSY` (`tests/fixtures/claude-2.1.351.jsonl`,
// 20 Dec). Two things it draws differently, so two checks differ (`ClaudeLook`): the composer's
// `❯` is a lighter grey while a turn runs, and dialogs write their key hints in lower case
// ("esc to cancel", "enter to confirm"). `tests/claude_2_1_351.rs` shows both.

/// `P_ANSI`, re-expressed without look-ahead and `\Z` (see `boxmatch.rs` for the proof sketch):
/// a rule line (it may carry the session name), a composer line that is exactly `❯ NBSP` in the
/// default colour with at most one all-dim hint run, a rule line, then at most 8 footer lines
/// that do not start with a rule, up to the end of the screen.
const CLAUDE_P_ANSI_TOP: &str = r"^(?:\x1b\[[0-9;]*m)*─{8,}";
const CLAUDE_P_ANSI_LINE: &str =
    r"^(?:\x1b\[0m)*❯\xa0(?:\x1b\[0m\x1b\[2m[^\x1b\n]*\x1b\[0m)?[ \t]*$";
const CLAUDE_P_ANSI_BOTTOM: &str = r"^(?:\x1b\[[0-9;]*m)*─{8,}(?:\x1b\[[0-9;]*m)*[ \t]*";
const CLAUDE_P_ANSI_FORBID: &str = r"^(?:\x1b\[[0-9;]*m)*─{8}";

/// `P_TEXT`, the same box on plain text: the composer line is `❯`, an optional NBSP or space,
/// then blanks only.
const CLAUDE_P_TEXT_TOP: &str = r"^─{8,}";
const CLAUDE_P_TEXT_LINE: &str = r"^❯[\xa0 ]?[ \t]*$";
const CLAUDE_P_TEXT_BOTTOM: &str = r"^─{8,}[ \t]*";
const CLAUDE_P_TEXT_FORBID: &str = r"^─{8}";

/// `BUSY` (the prototype runs it on the SGR-stripped text): a spinner line or the footer hint.
/// The prototype runs it on the plain reads only; this crate runs it on the ANSI read too (see
/// `claude()`).
const CLAUDE_BUSY: &str = r"(?m)^[✢✳✶✻✽·*] \S[^\n]*…(?: |\s*$)|esc to interr";

/// Not in the prototype; added by this crate, run on the SGR-stripped text. After the composer
/// box (rule, `❯` line, rule), a later line that belongs to a dialog: a selection cursor (`❯`
/// indented, then a space and not a slash-menu entry), the edge of a bordered box, or a dialog's
/// key hint. `P_ANSI` and `P_TEXT` let up to 8 footer lines of any kind through, so a dialog
/// drawn under an empty composer would otherwise pass. Matched no capture judged empty.
const CLAUDE_DIALOG_BELOW: &str = r"(?m)^─{8,}[^\n]*\n❯[^\n]*\n─{8,}[^\n]*\n(?:[^\n]*\n)*?(?:[ \t]+❯ [^/…\s]|[ \t]*[╭╰│┌└]|[^\n]*(?:Esc to cancel|Enter to confirm))";
/// `CLAUDE_DIALOG_BELOW` for 2.1.351, whose dialogs write their key hints in lower case: the same
/// check, with the lower-case hints added to the capitalised ones.
const CLAUDE_DIALOG_BELOW_2_1_351: &str = r"(?m)^─{8,}[^\n]*\n❯[^\n]*\n─{8,}[^\n]*\n(?:[^\n]*\n)*?(?:[ \t]+❯ [^/…\s]|[ \t]*[╭╰│┌└]|[^\n]*(?:[Ee]sc to cancel|[Ee]nter to confirm))";

/// The composer's `❯` while a turn runs: grey 153 up to 2.1.330, grey 168 on 2.1.351.
const CLAUDE_WORKING_PROMPT: &str = r"(?m)^(?:\x1b\[[0-9;]*m)*\x1b\[38;2;153;153;153m❯\xa0";
const CLAUDE_WORKING_PROMPT_2_1_351: &str = r"(?m)^(?:\x1b\[[0-9;]*m)*\x1b\[38;2;168;168;168m❯\xa0";

/// What a tested Claude version draws differently, as far as the checks see it.
struct ClaudeLook {
    /// the reason rule for the grey `❯` of a running turn
    working_prompt: &'static str,
    /// the dialog-below check
    dialog_below: &'static str,
}

const LOOK_2_1_325: ClaudeLook = ClaudeLook {
    working_prompt: CLAUDE_WORKING_PROMPT,
    dialog_below: CLAUDE_DIALOG_BELOW,
};

const LOOK_2_1_351: ClaudeLook = ClaudeLook {
    working_prompt: CLAUDE_WORKING_PROMPT_2_1_351,
    dialog_below: CLAUDE_DIALOG_BELOW_2_1_351,
};

fn claude_box(name: &str, top: &str, line: &str, bottom: &str, forbid: &str) -> Check {
    Check {
        name: name.to_string(),
        on: View::AsRead,
        matcher: Matcher::Box(BoxPattern {
            top: top.to_string(),
            line: line.to_string(),
            bottom: bottom.to_string(),
            footer_max: 8,
            footer_forbid: forbid.to_string(),
        }),
    }
}

fn claude_plain_reasons() -> Vec<ReasonRule> {
    vec![
        // a slash or mention menu under the composer (its first entry may carry the cursor), or
        // the menu cursor on a command entry when the menu has pushed the composer off screen
        reason(
            Reason::Menu,
            View::NoSgr,
            r"(?m)^❯\xa0[/@][^\n]*\n─{8,}[^\n]*\n {2,}(?:❯ )?[/+*◇]|^ {2,}❯ [/…]\S",
        ),
        // a selection cursor of a dialog: `❯` indented, followed by a normal space
        reason(Reason::Dialog, View::NoSgr, r"(?m)^ +❯ \S"),
        // text in the composer line right under a rule, or shell mode (`!` in place of `❯`)
        reason(
            Reason::UnsentText,
            View::NoSgr,
            r"(?m)^─{8,}[^\n]*\n(?:❯\xa0[^\n]*\S|!)",
        ),
    ]
}

/// The must-not-match checks of every Claude read: `BUSY`, then a dialog below the composer.
fn claude_busy(look: &ClaudeLook) -> Vec<ReasonRule> {
    vec![
        ReasonRule {
            reason: Reason::Busy,
            check: regex("BUSY", View::NoSgr, CLAUDE_BUSY),
        },
        ReasonRule {
            reason: Reason::Dialog,
            check: regex("claude_dialog_below", View::NoSgr, look.dialog_below),
        },
    ]
}

/// The Claude Code set for one tested version (2.1.325 and 2.1.330 have the same patterns;
/// 2.1.351 differs in the two checks of `ClaudeLook`).
fn claude(version: &str, look: &ClaudeLook) -> PatternSet {
    let mut ansi_reasons = vec![
        // the composer's `❯` is grey while a turn runs
        reason(Reason::Busy, View::AsRead, look.working_prompt),
        reason(Reason::Busy, View::NoSgr, CLAUDE_BUSY),
    ];
    ansi_reasons.extend(claude_plain_reasons());
    PatternSet {
        harness: "claude".to_string(),
        version: version.to_string(),
        resting_status: Vec::new(),
        reads: vec![
            ReadRules {
                read: ReadKind::VisibleAnsi,
                empty: vec![claude_box(
                    "P_ANSI",
                    CLAUDE_P_ANSI_TOP,
                    CLAUDE_P_ANSI_LINE,
                    CLAUDE_P_ANSI_BOTTOM,
                    CLAUDE_P_ANSI_FORBID,
                )],
                // The prototype relies on the grey `❯` alone to reject a running turn on this
                // read. `BUSY` is added so that a theme or colour mode that draws the working
                // `❯` in the default colour is still rejected while the spinner line or "esc to
                // interrupt" is on screen. On the captures it matches no read judged empty.
                busy: claude_busy(look),
                // the read drops trailing spaces: three typed spaces read as `❯ NBSP`
                known_gap: Some(KnownGap::WhitespaceOnlyDraft),
                reasons: ansi_reasons,
            },
            // `visible` (plain) is not offered: the contract reads `visible_ansi`, and only
            // 2.1.330's and 2.1.351's captures have a plain visible read (2.1.325's only the
            // SGR-stripped ANSI read). The plain read was never evaluated as a read of its own.
            ReadRules {
                read: ReadKind::Detection,
                empty: vec![claude_box(
                    "P_TEXT",
                    CLAUDE_P_TEXT_TOP,
                    CLAUDE_P_TEXT_LINE,
                    CLAUDE_P_TEXT_BOTTOM,
                    CLAUDE_P_TEXT_FORBID,
                )],
                busy: claude_busy(look),
                known_gap: Some(KnownGap::WhitespaceOnlyDraft),
                reasons: claude_plain_reasons(),
            },
        ],
    }
}

// ------------------------------------------------------------------------------------------
// Codex 0.154.0. Prototype: tests/prototypes/codex_regex_eval.py.

/// The empty pattern on the ANSI read: the dim placeholder after a bold `›`, then two more lines,
/// the last one not blank, then the end of the screen. Since 28 Nov
/// herdr may serialise the composer line with a background colour after the
/// codes of each run (`\x1b[1m\x1b[48;2;67;71;81m›`) and padding after the placeholder; the
/// background is optional at those three places only, so the bold `›`, the plain space and the
/// dim placeholder are still required.
const CODEX_ANSI: &str = r"\x1b\[1m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?›\x1b\[0m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)? \x1b\[0m\x1b\[2m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?Ask Codex to do anything\x1b\[0m[^\n]*\r?\n[^\n]*\r?\n[^\n]*\S[^\n]*\s*\z";
/// The empty pattern on the plain read (here run on the SGR-stripped ANSI read). Blanks may
/// follow the placeholder (the 28 Nov padding).
const CODEX_PLAIN: &str = r"(?m)^› Ask Codex to do anything[ \t]*\n[ \t]*\n  \S[^\n]*\s*\z";
/// The busy pattern: the "Working (…s • esc to interrupt)" line.
const CODEX_BUSY: &str = r"(?m)^[•◦] [^\n]*\((?:\d+[hm] )*\d+s • esc to interrupt\)";
/// Not in the prototype; added by this crate. The user's last prompt is the last thing above an
/// empty composer: a turn was just submitted and neither the Working line nor herdr's status
/// shows it yet (verifier capture `turn1.065443`, herdr still `done`). Never matched a resting
/// screen in the captures. With the 28 Nov background the prompt cell and the composer may carry
/// the colour and lines of codes and blanks only; this check may only make a verdict stricter, so
/// it allows any codes there.
const CODEX_PROMPT_JUST_SENT: &str = r"(?m)^(?:\x1b\[0m)?\x1b\[1m\x1b\[2m(?:\x1b\[48;[0-9;]*m)?› \x1b\[0m[^\n]*\n(?:(?:\x1b\[[0-9;]*m)*  [^\n]*\n)*(?:(?:\x1b\[[0-9;]*m|[ \t])*\n)*(?:\x1b\[0m)?\x1b\[1m(?:\x1b\[48;[0-9;]*m)?›\x1b\[0m(?:\x1b\[48;[0-9;]*m)? \x1b\[0m\x1b\[2m(?:\x1b\[48;[0-9;]*m)?Ask Codex to do anything";

fn codex() -> PatternSet {
    PatternSet {
        harness: "codex".to_string(),
        version: "0.154.0".to_string(),
        // Verifier: status idle or done, and the composer pattern, and no
        // busy line; neither check replaces the other
        resting_status: vec!["idle".to_string(), "done".to_string()],
        reads: vec![ReadRules {
            read: ReadKind::VisibleAnsi,
            empty: vec![
                regex("codex_ansi", View::AsRead, CODEX_ANSI),
                regex("codex_plain", View::NoSgr, CODEX_PLAIN),
            ],
            busy: vec![
                ReasonRule {
                    reason: Reason::Busy,
                    check: regex("codex_busy", View::NoSgr, CODEX_BUSY),
                },
                ReasonRule {
                    reason: Reason::Busy,
                    check: regex(
                        "codex_prompt_just_sent",
                        View::AsRead,
                        CODEX_PROMPT_JUST_SENT,
                    ),
                },
            ],
            known_gap: None,
            reasons: vec![
                reason(
                    Reason::Dialog,
                    View::NoSgr,
                    r"(?m)^› \d+\. |Press enter to (?:confirm|continue)",
                ),
                reason(
                    Reason::Menu,
                    View::NoSgr,
                    r"(?m)Press enter to insert or esc to close|^  /[a-z-]+ {2,}\S",
                ),
                reason(Reason::UnsentText, View::NoSgr, r"(?m)^›"),
            ],
        }],
    }
}

// ------------------------------------------------------------------------------------------
// Pi 1.6.1. Prototypes: tests/prototypes/pi_composer_check.py (detection) and the ANSI form
// in tests/prototypes/pi_ansi_pattern.txt.

/// On the detection read: a plain rule, one blank line, a plain rule, then one to four
/// non-rule lines up to the end.
const PI_DETECTION: &str = r"(?m)^─{10,}\n[ \t]*\n─{10,}\n(?:[^─\n][^\n]*\n?){1,4}\s*\z";
/// On the ANSI read: the same, with Pi's own cursor (a reverse-video blank) at column 0 of the
/// composer line.
const PI_ANSI: &str = r"(?m)^(?:\x1b\[[0-9;]*m)*─{10,}(?:\x1b\[[0-9;]*m)*\n\x1b\[0m\x1b\[7m \x1b\[0m *\n(?:\x1b\[[0-9;]*m)*─{10,}(?:\x1b\[[0-9;]*m)*\n(?:(?:\x1b\[[0-9;]*m)*[^─\n]*\n?){1,4}\s*\z";

/// Not in the prototype; added by this crate, run on the SGR-stripped text (as the next two).
/// Pi's Working rule, wherever it is on screen.
const PI_WORKING: &str = r"(?m)^── \S+ Working ─";
/// After the empty composer box (rule, blank line, rule): a selection dialog's key hint.
/// `pi_detection` and `pi_ansi` let up to 4 footer lines of any kind through, so a dialog drawn
/// there would otherwise pass. Matched no capture judged empty.
const PI_DIALOG_BELOW: &str =
    r"(?m)^─{10,}[ \t]*\n[ \t]*\n─{10,}[ \t]*\n(?:[^\n]*\n)*?[^\n]*↑↓ navigate";
/// After the empty composer box: a menu or dialog cursor (`→`), or a menu's `(n/m)` counter.
/// Only below the box, because a model's answer above it may well start a line with `→`.
const PI_MENU_BELOW: &str =
    r"(?m)^─{10,}[ \t]*\n[ \t]*\n─{10,}[ \t]*\n(?:[^\n]*\n)*?(?:[ \t]*→ \S|  \(\d+/\d+\)[ \t]*$)";

/// The must-not-match checks of both Pi reads.
fn pi_busy() -> Vec<ReasonRule> {
    vec![
        ReasonRule {
            reason: Reason::Busy,
            check: regex("pi_working", View::NoSgr, PI_WORKING),
        },
        ReasonRule {
            reason: Reason::Dialog,
            check: regex("pi_dialog_below", View::NoSgr, PI_DIALOG_BELOW),
        },
        ReasonRule {
            reason: Reason::Menu,
            check: regex("pi_menu_below", View::NoSgr, PI_MENU_BELOW),
        },
    ]
}

fn pi_reasons() -> Vec<ReasonRule> {
    vec![
        reason(Reason::Busy, View::NoSgr, r"(?m)^── \S+ Working ─"),
        reason(Reason::Dialog, View::NoSgr, r"↑↓ navigate"),
        reason(
            Reason::Menu,
            View::NoSgr,
            r"(?m)^→ \S|^  \(\d+/\d+\)[ \t]*$",
        ),
        // text between the last two rules, or more than one line there
        reason(
            Reason::UnsentText,
            View::NoSgr,
            r"(?m)^─{10,}[ \t]*\n(?:[^─\n][^\n]*\n)*?[^─\n]*\S[^\n]*\n(?:[^─\n][^\n]*\n)*─{10,}[ \t]*$|^─{10,}[ \t]*\n[ \t]*\n(?:[ \t]*\n)+─{10,}[ \t]*$",
        ),
        // ANSI read: something left of Pi's reverse-video cursor on the composer line
        reason(
            Reason::UnsentText,
            View::AsRead,
            r"(?m)^(?:\x1b\[[0-9;]*m)*─{10,}(?:\x1b\[[0-9;]*m)*\n(?:\x1b\[[0-9;]*m)*[^\x1b\n]+(?:\x1b\[[0-9;]*m)*\x1b\[7m",
        ),
    ]
}

fn pi() -> PatternSet {
    PatternSet {
        harness: "pi".to_string(),
        version: "1.6.1".to_string(),
        resting_status: Vec::new(),
        reads: vec![
            ReadRules {
                read: ReadKind::Detection,
                empty: vec![regex("pi_detection", View::AsRead, PI_DETECTION)],
                busy: pi_busy(),
                // one typed space reads exactly like the empty composer
                known_gap: Some(KnownGap::WhitespaceOnlyDraft),
                reasons: pi_reasons(),
            },
            ReadRules {
                read: ReadKind::VisibleAnsi,
                empty: vec![regex("pi_ansi", View::AsRead, PI_ANSI)],
                busy: pi_busy(),
                // closed while the cursor is at the end of the spaces; open when it was moved to
                // column 0, where the line is byte for byte the empty one
                known_gap: Some(KnownGap::WhitespaceOnlyDraft),
                reasons: pi_reasons(),
            },
        ],
    }
}

// ------------------------------------------------------------------------------------------
// Cursor's `cursor-agent` 2026.09.02-c22c1a3. Prototype:
// tests/prototypes/cursor_composer_check.py; the strings are the prototype's, with Python's `\Z`
// written `\z` and the Braille range written `\x{...}`.

/// The empty pattern on the ANSI read: the top rule (lower half blocks); the composer line with
/// the dim arrow and Cursor's reverse-video cursor on the first letter of one of the two dim
/// placeholders seen (a fresh start, and after a turn or a resume), then only padding up to the
/// end of the line, so the "ctrl+c to stop" hint a turn draws there does not fit; the bottom rule
/// (upper half blocks); then two or three footer lines that each start with two spaces (the
/// model line and the folder line, which wraps in a narrow pane), then the end of the screen.
/// One background code is allowed at each place the captures carry one, as for Codex.
const CURSOR_ANSI: &str = concat!(
    r"(?m)^ (?:\x1b\[[0-9;]*m)*▄{10,}(?:\x1b\[[0-9;]*m)*[ \t]*\n",
    r" \x1b\[0m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)? \x1b\[0m\x1b\[2m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?→ \x1b\[0m\x1b\[7m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?",
    r"(?:P\x1b\[0m\x1b\[2m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?lan, search, build anything|A\x1b\[0m\x1b\[2m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?dd a follow-up)",
    r"\x1b\[0m(?:(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?[ \t]*\x1b\[0m)?[ \t]*\n",
    r" (?:\x1b\[[0-9;]*m)*▀{10,}(?:\x1b\[[0-9;]*m)*[ \t]*\n",
    r"  \S[^\n]*(?:\n  \S[^\n]*){1,2}\s*\z",
);
/// The stop hint a running turn draws at the end of the composer line.
const CURSOR_STOP_HINT: &str = r"ctrl\+c to stop";
/// The spinner line above the composer (`⠰⠰ Working`, `Composing`, `Running`, `Thinking`): it is
/// on screen in a turn's first second, before the stop hint (two captures).
const CURSOR_SPINNER: &str = r"(?m)^[ \t]*[\x{2800}-\x{28FF}]+[ \t]+[A-Za-z]+ing\b";
/// The running task count a turn draws under the composer (`1 task`).
const CURSOR_TASKS: &str = r"(?m)^[ \t]*[1-9][0-9]*[ \t]+(?:background[ \t]+)?tasks?[ \t]*$";
/// Not captured: the words of herdr's own detection rules for Cursor's approval prompts
/// (`remote:cursor.toml` 2026.08.03.1). The owner's configuration runs every command without
/// asking, so no prompt was ever drawn; this check can only make a verdict stricter.
const CURSOR_APPROVAL: &str = r"(?i)run \(once\) \(y\)|skip \(esc or n\)|\(y\) \(enter\)|keep \(n\)|waiting for approval|write to this file\?";

fn cursor() -> PatternSet {
    PatternSet {
        harness: "cursor".to_string(),
        version: "2026.09.02-c22c1a3".to_string(),
        // as Codex: herdr's status is required and must be resting; the patterns alone do not
        // see a prompt submitted a moment ago
        resting_status: vec!["idle".to_string(), "done".to_string()],
        reads: vec![ReadRules {
            read: ReadKind::VisibleAnsi,
            empty: vec![regex("cursor_ansi", View::AsRead, CURSOR_ANSI)],
            busy: vec![
                ReasonRule {
                    reason: Reason::Busy,
                    check: regex("cursor_stop_hint", View::NoSgr, CURSOR_STOP_HINT),
                },
                ReasonRule {
                    reason: Reason::Busy,
                    check: regex("cursor_spinner", View::NoSgr, CURSOR_SPINNER),
                },
                ReasonRule {
                    reason: Reason::Busy,
                    check: regex("cursor_tasks", View::NoSgr, CURSOR_TASKS),
                },
                ReasonRule {
                    reason: Reason::Dialog,
                    check: regex("cursor_approval", View::NoSgr, CURSOR_APPROVAL),
                },
            ],
            // a composer of only spaces draws the arrow without the dim code and the cursor
            // after the spaces, so it is `UnsentText`; nothing was seen that reads as empty
            known_gap: None,
            reasons: vec![
                // the slash menu under the composer: its entries are indented by three or more
                reason(Reason::Menu, View::NoSgr, r"(?m)^ {3,}(?:→ )?/\S"),
                // typed text: the composer line's arrow is not dim
                reason(
                    Reason::UnsentText,
                    View::AsRead,
                    r"(?m)^ \x1b\[0m(?:\x1b\[48;[0-9;]*m)? → ",
                ),
            ],
        }],
    }
}

/// The tested sets, one per harness and tested version. Each harness's oldest tested version
/// comes first.
pub fn builtin_sets() -> Vec<PatternSet> {
    vec![
        claude("2.1.325", &LOOK_2_1_325),
        claude("2.1.330", &LOOK_2_1_325),
        claude("2.1.351", &LOOK_2_1_351),
        codex(),
        pi(),
        cursor(),
    ]
}

/// The built-in set for a manifest id and an exact tested version, if there is one.
pub fn builtin(harness: &str, version: &str) -> Option<PatternSet> {
    builtin_sets()
        .into_iter()
        .find(|s| s.harness == harness && s.version == version.trim())
}

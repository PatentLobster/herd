//! Hand-made screens in the layouts of the three harnesses, for edges no capture has, and the
//! check-level expectations ("edges") that pin parts of the patterns the captures do not
//! constrain. `tests/hand_made.rs` asserts every edge with the built-in sets; `tests/mutation.rs`
//! requires that each `Edges` mutation breaks at least one of them.

use herd_composer::{strip_sgr, ReadKind};

use super::load;

const GREY_RULE: &str = "\x1b[0m\x1b[38;2;136;136;136m";
const RESET: &str = "\x1b[0m";
pub const CLAUDE_RULE: &str = "────────────────────────────────────────";

/// A Claude ANSI screen: `above` lines, the box (top rule with a session name, `composer`,
/// bottom rule), then `footer` lines. Lines are used as given.
pub fn claude_ansi(above: &[&str], composer: &str, footer: &[&str]) -> String {
    claude_ansi_top(
        above,
        &format!("{GREY_RULE}{CLAUDE_RULE} spike-a ─{RESET}"),
        composer,
        footer,
    )
}

/// As [`claude_ansi`], with the top rule line given.
pub fn claude_ansi_top(above: &[&str], top: &str, composer: &str, footer: &[&str]) -> String {
    let mut lines: Vec<String> = vec![String::new()];
    lines.extend(above.iter().map(|s| s.to_string()));
    lines.push(String::new());
    lines.push(top.to_string());
    lines.push(composer.to_string());
    lines.push(format!("{GREY_RULE}{CLAUDE_RULE}{RESET}"));
    lines.extend(footer.iter().map(|s| s.to_string()));
    lines.join("\n") + "\n"
}

/// Claude's resting footer line.
pub const CLAUDE_FOOTER: &str =
    "  \x1b[0m\x1b[38;2;153;153;153m⏸ manual mode on · ? for shortcuts\x1b[0m";

/// The same screen as a plain (detection) read.
pub fn plain(ansi: &str) -> String {
    strip_sgr(ansi).into_owned()
}

pub const PI_RULE: &str = "─────────────────────────────────────────────";
pub const PI_FOOTER: [&str; 2] = [
    "/repo (main)",
    "$0.000 (sub) 0.0%/272k (auto)        model-x • medium",
];

/// A Pi detection screen: `above` lines, the empty composer box, then `footer` lines.
pub fn pi_detection(above: &[&str], footer: &[&str]) -> String {
    let mut lines: Vec<String> = vec![String::new()];
    lines.extend(above.iter().map(|s| s.to_string()));
    lines.push(String::new());
    lines.push(PI_RULE.to_string());
    lines.push(String::new());
    lines.push(PI_RULE.to_string());
    lines.extend(footer.iter().map(|s| s.to_string()));
    lines.join("\n") + "\n"
}

/// The same layout as Pi's ANSI read: coloured rules, Pi's reverse-video cursor at column 0 of
/// the composer line, dim footer lines.
pub fn pi_ansi(above: &[&str], footer: &[&str]) -> String {
    let rule = format!("\x1b[0m\x1b[38;5;240m{PI_RULE}\x1b[0m");
    let mut lines: Vec<String> = vec![String::new()];
    lines.extend(above.iter().map(|s| s.to_string()));
    lines.push(String::new());
    lines.push(rule.clone());
    lines.push(format!("\x1b[0m\x1b[7m \x1b[0m{}", " ".repeat(44)));
    lines.push(rule);
    lines.extend(footer.iter().map(|s| format!("\x1b[0m\x1b[2m{s}\x1b[0m")));
    lines.join("\n")
}

/// A real Codex resting screen (the first `idle` capture's ANSI read, LF line ends).
pub fn codex_idle() -> String {
    load("codex")
        .into_iter()
        .find(|c| c.state == "idle" && c.reads.contains_key(&ReadKind::VisibleAnsi))
        .unwrap()
        .reads[&ReadKind::VisibleAnsi]
        .replace("\r\n", "\n")
}

/// One check-level expectation on a hand-made screen.
#[derive(Clone, Debug)]
pub struct Edge {
    pub harness: &'static str,
    pub read: ReadKind,
    pub text: String,
    pub check: &'static str,
    pub matches: bool,
    pub what: &'static str,
}

fn edge(
    harness: &'static str,
    read: ReadKind,
    text: String,
    check: &'static str,
    matches: bool,
    what: &'static str,
) -> Edge {
    Edge {
        harness,
        read,
        text,
        check,
        matches,
        what,
    }
}

pub fn edges() -> Vec<Edge> {
    use ReadKind::{Detection as D, VisibleAnsi as A};
    let nb = "❯\u{a0}";
    let f = [CLAUDE_FOOTER];
    let c_empty = claude_ansi(&[], nb, &f);
    let codex = codex_idle();
    let codex_lines: Vec<&str> = codex.split('\n').collect();
    let ph = codex_lines
        .iter()
        .position(|l| l.contains("Ask Codex to do anything"))
        .unwrap();
    let mut codex_text_under = codex_lines.clone();
    codex_text_under[ph + 1] = "xx";
    let five = ["line a", "line b", "line c", "line d", "line e"];
    let pi_footer_plus_five: Vec<&str> = PI_FOOTER.iter().chain(five.iter()).copied().collect();
    let pi_gate = [
        " → Yes",
        "   No",
        " ↑↓ navigate  enter select  escape cancel",
    ];
    vec![
        // ---- Claude: the box
        edge("claude", A, c_empty.clone(), "P_ANSI", true, "base screen"),
        edge(
            "claude",
            A,
            claude_ansi(&[], "❯\u{a0}\x1b[0m\x1b[2mTry this\x1b[0m", &f),
            "P_ANSI",
            true,
            "an all-dim hint",
        ),
        edge(
            "claude",
            A,
            claude_ansi(&[], "❯\u{a0}\x1b[0m\x1b[2mTry \x1b[1mthis\x1b[0m", &f),
            "P_ANSI",
            false,
            "a hint run that contains another SGR code",
        ),
        edge(
            "claude",
            A,
            claude_ansi(&[], "\x1b[38;2;153;153;153m❯\u{a0}", &f),
            "P_ANSI",
            false,
            "a grey ❯ (a running turn) with no spinner or hint on screen",
        ),
        edge(
            "claude",
            A,
            claude_ansi_top(&[], &format!("x{CLAUDE_RULE}"), nb, &f),
            "P_ANSI",
            false,
            "top rule not at the start of its line",
        ),
        edge(
            "claude",
            A,
            claude_ansi(&[], nb, &[CLAUDE_FOOTER, CLAUDE_RULE]),
            "P_ANSI",
            false,
            "a rule line in the footer",
        ),
        edge(
            "claude",
            D,
            plain(&claude_ansi(&[], nb, &[CLAUDE_FOOTER, CLAUDE_RULE])),
            "P_TEXT",
            false,
            "a rule line in the footer",
        ),
        edge(
            "claude",
            D,
            plain(&claude_ansi(&[], "❯x", &f)),
            "P_TEXT",
            false,
            "one character after ❯",
        ),
        // ---- Claude: BUSY
        edge(
            "claude",
            D,
            plain(&claude_ansi(
                &[],
                nb,
                &["  ⏸ manual mode on · esc to interrupt"],
            )),
            "BUSY",
            true,
            "only the footer hint",
        ),
        edge(
            "claude",
            D,
            plain(&claude_ansi(&["✻ Thinking…"], nb, &f)),
            "BUSY",
            true,
            "only the spinner line",
        ),
        edge(
            "claude",
            D,
            plain(&claude_ansi(&["- loading…"], nb, &f)),
            "BUSY",
            false,
            "a list line ending in … (not a spinner)",
        ),
        edge(
            "claude",
            D,
            plain(&claude_ansi(&["press esc to go back"], nb, &f)),
            "BUSY",
            false,
            "\"esc\" in other words",
        ),
        edge(
            "claude",
            D,
            plain(&claude_ansi(&["  * reading files…"], nb, &f)),
            "BUSY",
            false,
            "an indented bullet ending in …",
        ),
        edge(
            "claude",
            A,
            claude_ansi(
                &["\x1b[0m\x1b[38;2;215;119;87m✻ Thinking…\x1b[0m"],
                nb,
                &["  \x1b[0m\x1b[38;2;153;153;153mesc to interrupt\x1b[0m"],
            ),
            "BUSY",
            true,
            "working screen with the ❯ in the default colour (ANSI read)",
        ),
        // ---- Claude: a dialog below the composer
        edge(
            "claude",
            A,
            c_empty.clone(),
            "claude_dialog_below",
            false,
            "base screen",
        ),
        edge(
            "claude",
            A,
            claude_ansi(&[], nb, &["  ❯ 1. Yes", "    2. No"]),
            "claude_dialog_below",
            true,
            "a selection list under the composer",
        ),
        edge(
            "claude",
            D,
            plain(&claude_ansi(
                &[],
                nb,
                &["╭──────────────╮", "│ Allow this?  │", "╰──────────────╯"],
            )),
            "claude_dialog_below",
            true,
            "a bordered box under the composer",
        ),
        edge(
            "claude",
            D,
            plain(&claude_ansi(
                &[],
                nb,
                &[" Enter to confirm · Esc to cancel"],
            )),
            "claude_dialog_below",
            true,
            "a dialog key hint under the composer",
        ),
        edge(
            "claude",
            A,
            claude_ansi(&["  ❯ 1. Yes (in the transcript)"], nb, &f),
            "claude_dialog_below",
            false,
            "a selection-like line above the box",
        ),
        // ---- Codex
        edge("codex", A, codex.clone(), "codex_ansi", true, "base screen"),
        edge(
            "codex",
            A,
            codex.clone(),
            "codex_plain",
            true,
            "base screen",
        ),
        edge(
            "codex",
            A,
            format!("{}\nextra one\nextra two\n", codex.trim_end()),
            "codex_ansi",
            false,
            "non-blank lines after the footer",
        ),
        edge(
            "codex",
            A,
            codex_text_under.join("\n"),
            "codex_plain",
            false,
            "text on the line under the composer",
        ),
        // ---- Pi
        edge(
            "pi",
            D,
            pi_detection(&[], &PI_FOOTER),
            "pi_detection",
            true,
            "base screen",
        ),
        edge(
            "pi",
            A,
            pi_ansi(&[], &PI_FOOTER),
            "pi_ansi",
            true,
            "base screen",
        ),
        edge(
            "pi",
            D,
            pi_detection(&[], &pi_footer_plus_five),
            "pi_detection",
            false,
            "seven footer lines",
        ),
        edge(
            "pi",
            D,
            pi_detection(&["── ⠋ Working ──────────────"], &PI_FOOTER),
            "pi_working",
            true,
            "a Working rule above a full box",
        ),
        edge(
            "pi",
            D,
            pi_detection(&[], &pi_gate),
            "pi_dialog_below",
            true,
            "the gate's lines under the composer",
        ),
        edge(
            "pi",
            A,
            pi_ansi(&[], &pi_gate),
            "pi_dialog_below",
            true,
            "the gate's lines under the composer (ANSI read)",
        ),
        edge(
            "pi",
            A,
            pi_ansi(&[], &["→ settings        Open settings menu", PI_FOOTER[0]]),
            "pi_menu_below",
            true,
            "a menu cursor under the composer",
        ),
        edge(
            "pi",
            D,
            pi_detection(&[], &["  model   Select model", "  (1/50)"]),
            "pi_menu_below",
            true,
            "a menu counter under the composer",
        ),
        edge(
            "pi",
            D,
            pi_detection(&["→ a line of the model's answer"], &PI_FOOTER),
            "pi_menu_below",
            false,
            "an arrow line above the box",
        ),
    ]
}

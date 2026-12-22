//! Fixture loading and the expected verdict for every state label.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use herd_composer::{
    strip_sgr, CompiledSet, KnownGap, PatternSet, Read, ReadKind, Reason, Verdict,
};
use serde_json::Value;

pub mod hand;

pub const FILES: [(&str, &str); 3] = [
    ("claude", "claude-2.1.325.jsonl"),
    ("codex", "codex-0.154.0.jsonl"),
    ("pi", "pi-1.6.1.jsonl"),
];

pub fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// One capture.
#[derive(Clone, Debug)]
pub struct Capture {
    pub harness: &'static str,
    pub file: &'static str,
    pub line: usize,
    pub source: String,
    pub origin: String,
    pub state: String,
    pub size: String,
    pub herdr_status: Option<String>,
    pub reads: BTreeMap<ReadKind, String>,
}

pub fn load(harness: &'static str) -> Vec<Capture> {
    load_file(
        harness,
        FILES.iter().find(|(h, _)| *h == harness).unwrap().1,
    )
}

/// The captures of one fixture file, also of one that is not in `FILES`: a further tested
/// version of a harness, with its own test file (`claude_2_1_330.rs`, `claude_2_1_351.rs`).
pub fn load_file(harness: &'static str, file: &'static str) -> Vec<Capture> {
    let text = fs::read_to_string(fixture_dir().join(file)).expect("fixture file");
    text.lines()
        .enumerate()
        .map(|(line, l)| {
            let v: Value = serde_json::from_str(l).expect("fixture line is JSON");
            let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
            let mut reads = BTreeMap::new();
            if let Some(a) = s("visible_ansi") {
                reads.insert(ReadKind::VisibleAnsi, a);
            }
            if let Some(p) = s("visible") {
                reads.insert(ReadKind::Visible, p);
            }
            if let Some(d) = s("detection") {
                reads.insert(ReadKind::Detection, d);
            }
            // Claude: the fixture has no plain visible read; the prototype ran P_TEXT on the
            // SGR-stripped ANSI read. The crate does not offer Claude's `visible` read (the
            // labels expect Unsupported), but the stand-in stays here so that the prototype
            // comparison still covers the regex engines on it (parity.rs).
            if harness == "claude" && !reads.contains_key(&ReadKind::Visible) {
                if let Some(a) = reads.get(&ReadKind::VisibleAnsi) {
                    let plain = strip_sgr(&a.replace("\r\n", "\n")).into_owned();
                    reads.insert(ReadKind::Visible, plain);
                }
            }
            Capture {
                harness,
                file,
                line,
                source: s("source").unwrap(),
                origin: s("origin").unwrap(),
                state: s("state").unwrap(),
                size: s("size").unwrap(),
                herdr_status: s("herdr_status"),
                reads,
            }
        })
        .collect()
}

pub fn load_all() -> Vec<Capture> {
    FILES.iter().flat_map(|(h, _)| load(h)).collect()
}

/// What the state label says the verdict must be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expect {
    Empty,
    /// Not empty, with one of these reasons (any reason when the list is empty).
    Not(&'static [Reason]),
    /// The named exception: accepted as empty, with this gap reported.
    Gap(KnownGap),
    /// This read kind has no tested pattern for the harness.
    Unsupported,
}

fn claude(state: &str, read: ReadKind) -> Expect {
    use Expect::*;
    // the plain visible read is not offered: only its SGR-stripped stand-in was ever evaluated
    if read == ReadKind::Visible {
        return Unsupported;
    }
    let plain = read != ReadKind::VisibleAnsi;
    match state {
        "idle-empty"
        | "idle-after-clear"
        | "idle-after-hook-error"
        | "idle-after-turn"
        | "idle-bgwait"
        | "idle-bgwait-cleared"
        | "idle-resumed"
        | "after-sleep-prompt"
        // 2.1.330: after a denied permission prompt, after a rejected plan
        | "idle-after-deny"
        | "idle-after-plan-reject"
        // 2.1.351: after Esc stopped a turn ("Interrupted" above the composer)
        | "idle-after-interrupt" => Empty,
        // a dim hint: empty on the ANSI read; on plain text it cannot be told from typed text
        // (2.1.330 `idle-after-ctrl-u`: the start-up hint is back after the draft was deleted;
        // 2.1.351 `idle-after-ctrl-c`: the same after Ctrl+C cleared a draft, "ctrl+c again to
        // exit" in the footer)
        "idle-placeholder" | "idle-suggestion" | "idle-after-ctrl-u" | "idle-after-ctrl-c" => {
            if plain {
                Not(&[Reason::UnsentText])
            } else {
                Empty
            }
        }
        "idle-unsent"
        | "idle-unsent-long"
        | "idle-unsent-slash-esc"
        | "idle-unsent-bang"
        | "idle-pasted" => Not(&[Reason::UnsentText]),
        "idle-unsent-spaces" => Gap(KnownGap::WhitespaceOnlyDraft),
        "slash-menu" | "idle-unsent-at" => Not(&[Reason::Menu]),
        "blocked" | "trust" | "plan-dialog" => Not(&[Reason::Dialog]),
        "working" | "working-auto" | "working-queued" | "working-unsent" => Not(&[Reason::Busy]),
        // the screen left behind after /exit and after kill -9
        "dead-after-exit" | "dead-after-kill" => Not(&[]),
        other => panic!("claude: no expectation for state {other}"),
    }
}

fn codex(state: &str, read: ReadKind) -> Expect {
    use Expect::*;
    if read != ReadKind::VisibleAnsi {
        return Unsupported;
    }
    match state {
        "idle" | "idle-after-esc" | "idle-bgterm" | "idle-big" | "idle-small" | "idle-fresh"
        | "n39-idle" | "turn-finished" | "after-deny-big" => Empty,
        // a draft that starts a `/` or `$` token opens a menu over the composer; the labels do
        // not say whether it was open at that instant, the screen does
        s if s.starts_with("unsent") || s.starts_with("n39-unsent") => {
            Not(&[Reason::UnsentText, Reason::Menu])
        }
        s if s.starts_with("working")
            || s == "n39-working"
            || s == "turn-working"
            || s == "turn-submitted" =>
        {
            Not(&[Reason::Busy])
        }
        s if s.starts_with("blocked") || s.starts_with("dialog") => Not(&[Reason::Dialog]),
        other => panic!("codex: no expectation for state {other}"),
    }
}

fn pi(state: &str, read: ReadKind) -> Expect {
    use Expect::*;
    if read == ReadKind::Visible {
        return Unsupported;
    }
    let ansi = read == ReadKind::VisibleAnsi;
    match state {
        "idle_empty"
        | "idle_empty_after_api_error"
        | "idle_empty_after_ctrl_c"
        | "idle_empty_after_turns"
        | "empty_after_ctrlc"
        | "empty_after_error"
        | "empty_after_menu"
        | "empty_after_turns"
        | "empty_again"
        | "empty_fresh"
        | "stub_idle_empty"
        | "stub_idle_empty_after_turns" => Empty,
        // spaces with the cursor at their end: the ANSI read shows the cursor shifted
        "idle_unsent_one_space" | "one_space" | "four_spaces" => {
            if ansi {
                Not(&[Reason::UnsentText])
            } else {
                Gap(KnownGap::WhitespaceOnlyDraft)
            }
        }
        // spaces with the cursor moved to column 0: byte for byte the empty composer
        "one_space_cursor_left" => Gap(KnownGap::WhitespaceOnlyDraft),
        "idle_unsent_text"
        | "idle_unsent_text_two_lines"
        | "unsent_text"
        | "shift_enter_blank"
        | "stub_idle_unsent_text" => Not(&[Reason::UnsentText]),
        "idle_command_menu" | "slash_menu" => Not(&[Reason::Menu]),
        "blocked_gate"
        | "blocked_gate_codemode"
        | "gate_dialog_b"
        | "gate_dialog_c"
        | "gate_dialog_codemode"
        | "stub_confirm_dialog"
        | "stub_gate_dialog"
        | "stub_trust_dialog" => Not(&[Reason::Dialog]),
        // labelled "gate dialog", but taken before the dialog was drawn: the screen shows Working
        "gate_dialog" => Not(&[]),
        s if s.starts_with("working") || s == "stub_working" => Not(&[Reason::Busy]),
        other => panic!("pi: no expectation for state {other}"),
    }
}

pub fn expect(harness: &str, state: &str, read: ReadKind) -> Expect {
    match harness {
        "claude" => claude(state, read),
        "codex" => codex(state, read),
        "pi" => pi(state, read),
        _ => unreachable!(),
    }
}

/// How one verdict compares with its label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Right,
    /// Empty where the label says not empty (or Empty without the gap the label names).
    FalsePositive,
    /// Not empty where the label says empty.
    FalseNegative,
    /// The named exception, accepted with its gap reported.
    GapAccepted,
    /// Not empty as the label says, but with another reason than the label names.
    WrongReason,
    /// Should have been Unsupported, or was Unsupported where a verdict was due.
    WrongSupport,
}

pub fn judge(expect: Expect, got: &Verdict) -> Outcome {
    use Outcome::*;
    match (expect, got) {
        (Expect::Unsupported, Verdict::Unsupported(_)) => Right,
        (Expect::Unsupported, Verdict::Empty { .. }) => FalsePositive,
        (Expect::Unsupported, Verdict::NotEmpty(_)) => WrongSupport,
        (_, Verdict::Unsupported(_)) => WrongSupport,
        (Expect::Empty, Verdict::Empty { .. }) => Right,
        (Expect::Empty, Verdict::NotEmpty(_)) => FalseNegative,
        (Expect::Gap(g), Verdict::Empty { known_gap }) if *known_gap == Some(g) => GapAccepted,
        (Expect::Gap(_), Verdict::Empty { .. }) => FalsePositive,
        (Expect::Gap(_), Verdict::NotEmpty(_)) => Right,
        (Expect::Not(_), Verdict::Empty { .. }) => FalsePositive,
        (Expect::Not(rs), Verdict::NotEmpty(got)) if rs.is_empty() || rs.contains(got) => Right,
        (Expect::Not(_), Verdict::NotEmpty(_)) => WrongReason,
    }
}

/// The read handed to the crate for a capture.
pub fn read_of<'a>(c: &'a Capture, kind: ReadKind, text: &'a str) -> Read<'a> {
    Read {
        kind,
        text,
        herdr_status: c.herdr_status.as_deref(),
    }
}

/// Where a read came from. The two screen files saved in the live runs are the stronger source;
/// the rest was found in session scratch directories, sanitised and added by this crate's
/// builder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Provenance {
    /// The saved screen files `claude-2.1.325-screens.jsonl` (ANSI reads) or
    /// `pi-1.6.1-screens.jsonl` (both reads).
    SpikeFixture,
    /// Claude's detection reads and verifier captures, all of Codex, Pi's verifier and stub
    /// captures.
    Scratch,
}

impl Provenance {
    pub fn as_str(self) -> &'static str {
        match self {
            Provenance::SpikeFixture => "spike fixture",
            Provenance::Scratch => "scratch",
        }
    }
}

pub fn provenance(c: &Capture, kind: ReadKind) -> Provenance {
    match (c.harness, c.source.as_str(), kind) {
        // the Visible stand-in is derived from the ANSI read
        ("claude", "runner", ReadKind::VisibleAnsi | ReadKind::Visible) => Provenance::SpikeFixture,
        ("pi", "runner", _) => Provenance::SpikeFixture,
        _ => Provenance::Scratch,
    }
}

/// One row of the evaluation.
#[derive(Clone, Debug)]
pub struct Row {
    pub harness: &'static str,
    pub state: String,
    pub size: String,
    pub read: ReadKind,
    pub origin: String,
    pub provenance: Provenance,
    pub verdict: Verdict,
    pub outcome: Outcome,
}

/// Runs a set over every capture of its harness, every read kind present.
pub fn evaluate(set: &CompiledSet, captures: &[Capture]) -> Vec<Row> {
    let mut rows = Vec::new();
    for c in captures {
        for (kind, text) in &c.reads {
            let verdict = set.check(&read_of(c, *kind, text));
            let outcome = judge(expect(c.harness, &c.state, *kind), &verdict);
            rows.push(Row {
                harness: c.harness,
                state: c.state.clone(),
                size: c.size.clone(),
                read: *kind,
                origin: c.origin.clone(),
                provenance: provenance(c, *kind),
                verdict,
                outcome,
            });
        }
    }
    rows
}

pub fn evaluate_set(set: &PatternSet) -> Result<Vec<Row>, herd_composer::PatternError> {
    let compiled = CompiledSet::new(set)?;
    let harness: &'static str = FILES.iter().find(|(h, _)| *h == set.harness).unwrap().0;
    Ok(evaluate(&compiled, &load(harness)))
}

/// The two checks in which the Claude 2.1.351 set differs from the 2.1.330 set, as
/// (text in 2.1.351's check, text in 2.1.330's check): the colour of the working `❯` in the
/// ANSI read's first reason rule, and the key hints of `claude_dialog_below`.
pub const CLAUDE_2_1_351_CHANGES: [(&str, &str); 2] = [
    ("168;168;168m❯", "153;153;153m❯"),
    (
        "(?:[Ee]sc to cancel|[Ee]nter to confirm)",
        "(?:Esc to cancel|Enter to confirm)",
    ),
];

/// The set with `from` replaced by `to` in every regex check (empty, busy and reason rules).
/// Panics when no check holds `from`.
pub fn replaced(set: &PatternSet, from: &str, to: &str) -> PatternSet {
    let mut set = set.clone();
    let mut changed = 0;
    for r in &mut set.reads {
        let checks = r
            .empty
            .iter_mut()
            .chain(r.busy.iter_mut().map(|b| &mut b.check))
            .chain(r.reasons.iter_mut().map(|b| &mut b.check));
        for c in checks {
            if let herd_composer::Matcher::Regex(s) = &mut c.matcher {
                if s.contains(from) {
                    *s = s.replace(from, to);
                    changed += 1;
                }
            }
        }
    }
    assert!(changed > 0, "{from:?} is in no check");
    set
}

pub fn builtin_set(harness: &str) -> PatternSet {
    herd_composer::builtin_sets()
        .into_iter()
        .find(|s| s.harness == harness)
        .unwrap()
}

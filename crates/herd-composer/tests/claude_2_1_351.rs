//! Claude Code 2.1.351.
//!
//! `tests/fixtures/claude-2.1.351.jsonl` holds the captures of the live run of 20 Dec in an
//! isolated herdr session, each with herdr's status read just before the three screen reads
//! (`visible_ansi`, `visible`, `detection`), sanitised one character for one. The composer box,
//! the dim hint and the spinner line are drawn as in 2.1.330, so every capture gets the same
//! verdict from the 2.1.330 set as from the 2.1.351 set. Two things are drawn differently, and the
//! 2.1.351 set differs from the 2.1.330 set in exactly those two checks:
//!
//! - the composer's `❯` while a turn runs is grey 168 (2.1.330: grey 153), so the reason rule
//!   that names it `Busy` looks for the new colour;
//! - dialogs write their key hints in lower case ("esc to cancel", "enter to confirm"), so the
//!   dialog-below check also looks for those words, and the trust dialog has its own pattern.
//!
//! The tests:
//!
//! - the sets: 2.1.351 is 2.1.330 with those two checks changed (each change has a caught
//!   mutation in `mutation.rs`, on screens built from these captures);
//! - labels: every capture, both checked reads, judged on the screen alone against its state
//!   label (`common::expect`): 0 false positives, 0 false negatives, 0 wrong reasons, the
//!   spaces-only draft accepted only with its named gap;
//! - with herdr's status as recorded: a status that is not resting is never `Empty`;
//! - start dialogs: `Trust` on exactly the trust captures, on both reads;
//! - fail closed: the plain visible read, the SGR-stripped ANSI read and the versions next to
//!   2.1.351 are `Unsupported`.

mod common;

use std::collections::BTreeMap;

use common::{
    expect, judge, load_file, replaced, Capture, Expect, Outcome, CLAUDE_2_1_351_CHANGES,
};
use herd_composer::{
    builtin, check_builtin, check_claude, knows, start_dialog, strip_sgr, KnownGap, Matcher,
    PatternSet, Read, ReadKind, Reason, StartDialog, Unsupported, Verdict,
};

const VERSION: &str = "2.1.351";
const FILE: &str = "claude-2.1.351.jsonl";
const CHECKED: [ReadKind; 2] = [ReadKind::VisibleAnsi, ReadKind::Detection];

fn captures() -> Vec<Capture> {
    let cs = load_file("claude", FILE);
    for c in &cs {
        assert_eq!(c.source, "runner", "line {}", c.line);
        assert_eq!(c.reads.len(), 3, "line {}", c.line);
    }
    cs
}

fn screen_only<'a>(c: &'a Capture, kind: ReadKind) -> Read<'a> {
    Read::new(kind, &c.reads[&kind])
}

fn resting(status: Option<&str>) -> bool {
    matches!(status, None | Some("idle") | Some("done"))
}

fn regex_of<'a>(set: &'a PatternSet, kind: ReadKind, name: &str) -> &'a str {
    let r = set.reads.iter().find(|r| r.read == kind).unwrap();
    let c = r
        .busy
        .iter()
        .map(|b| &b.check)
        .find(|c| c.name == name)
        .unwrap();
    match &c.matcher {
        Matcher::Regex(s) => s,
        Matcher::Box(_) => unreachable!(),
    }
}

// ---------------------------------------------------------------------------------------------
// The sets.

#[test]
fn the_2_1_351_set_is_the_2_1_330_set_with_two_checks_changed() {
    let new = builtin("claude", VERSION).expect("a built-in 2.1.351 set");
    let mut old = builtin("claude", "2.1.330").expect("the built-in 2.1.330 set");
    old.version = VERSION.to_string();
    assert_ne!(new, old);
    // the working `❯` colour in the ANSI read's first reason rule, and the key hints of the
    // dialog-below check on both reads: nothing else differs
    let mut back = new.clone();
    for (now, before) in CLAUDE_2_1_351_CHANGES {
        back = replaced(&back, now, before);
    }
    assert_eq!(back, old);
    let (hints, _) = CLAUDE_2_1_351_CHANGES[1];
    for kind in CHECKED {
        assert!(regex_of(&new, kind, "claude_dialog_below").contains(hints));
    }
    assert!(knows("claude", VERSION));
    assert!(knows("claude", " 2.1.351\n"));
    assert!(
        knows("claude", "2.1.330") && knows("claude", "2.1.325"),
        "the older versions stay tested"
    );
}

#[test]
fn both_sets_give_the_same_verdict_on_both_fixtures() {
    // The two changes touch screens no capture shows (`mutation.rs` builds them), so on every
    // real screen of either version the verdict is the same, reasons included.
    let mut n = 0;
    for file in ["claude-2.1.330.jsonl", FILE] {
        for c in load_file("claude", file) {
            for (kind, text) in &c.reads {
                let read = Read::new(*kind, text);
                assert_eq!(
                    check_claude("2.1.330", &read),
                    check_claude(VERSION, &read),
                    "{file} line {} {}",
                    c.line,
                    kind.as_str()
                );
                n += 1;
            }
        }
    }
    assert_eq!(n, (157 + 197) * 3);
}

// ---------------------------------------------------------------------------------------------
// Labels.

#[derive(Default)]
struct Tally {
    n: usize,
    empty: usize,
    bad: usize,
}

#[test]
fn every_capture_gets_the_verdict_its_state_says() {
    let mut table: BTreeMap<(&'static str, String, String), Tally> = BTreeMap::new();
    let mut bad = Vec::new();
    let mut gap = 0;
    for c in captures() {
        for kind in CHECKED {
            let v = check_claude(VERSION, &screen_only(&c, kind));
            let outcome = judge(expect("claude", &c.state, kind), &v);
            let t = table
                .entry((kind.as_str(), c.state.clone(), c.size.clone()))
                .or_default();
            t.n += 1;
            t.empty += v.is_empty() as usize;
            match outcome {
                Outcome::Right => {}
                Outcome::GapAccepted => gap += 1,
                o => {
                    t.bad += 1;
                    bad.push(format!(
                        "{o:?}: line {} {} {} {}: {v:?}",
                        c.line,
                        kind.as_str(),
                        c.state,
                        c.origin
                    ));
                }
            }
        }
    }
    println!(
        "\nclaude {VERSION}, screen alone\n{:<13} {:<24} {:<7} {:>3} {:>5} {:>3}",
        "read", "state", "size", "n", "empty", "bad"
    );
    for ((read, state, size), t) in &table {
        println!(
            "{read:<13} {state:<24} {size:<7} {:>3} {:>5} {:>3}",
            t.n, t.empty, t.bad
        );
    }
    assert!(bad.is_empty(), "{bad:#?}");
    // the spaces-only draft, two captures per size, on both reads
    assert_eq!(gap, 8);
    let empty: usize = table.values().map(|t| t.empty).sum();
    let ansi_empty: usize = table
        .iter()
        .filter(|((r, ..), _)| *r == "visible_ansi")
        .map(|(_, t)| t.empty)
        .sum();
    // resting screens: 53 with an empty composer, 28 with a dim hint (Empty on the ANSI read
    // only), 4 with only spaces typed (the named gap)
    assert_eq!(ansi_empty, 53 + 28 + 4);
    assert_eq!(empty, ansi_empty + 53 + 4);
}

#[test]
fn the_states_cover_what_2_1_330_covered_at_two_sizes() {
    let cs = captures();
    let sizes = |state: &str| {
        let mut s: Vec<&str> = cs
            .iter()
            .filter(|c| c.state == state)
            .map(|c| c.size.as_str())
            .collect();
        s.sort_unstable();
        s.dedup();
        s
    };
    for state in [
        "trust",
        "idle-placeholder",
        "idle-empty",
        "idle-after-turn",
        "idle-after-clear",
        "idle-after-ctrl-u",
        "idle-after-ctrl-c",
        "idle-after-deny",
        "idle-after-plan-reject",
        "idle-after-interrupt",
        "idle-suggestion",
        "idle-unsent",
        "idle-unsent-long",
        "idle-unsent-spaces",
        "idle-unsent-bang",
        "idle-unsent-slash-esc",
        "idle-unsent-at",
        "slash-menu",
        "working",
        "working-auto",
        "working-queued",
        "working-unsent",
        "blocked",
        "plan-dialog",
    ] {
        assert_eq!(sizes(state), ["120x40", "57x38"], "{state}");
    }
    for state in ["idle-resumed", "dead-after-exit", "dead-after-kill"] {
        assert_eq!(sizes(state).len(), 1, "{state}");
    }
    assert_eq!(cs.len(), 197);
}

// ---------------------------------------------------------------------------------------------
// herdr's status.

#[test]
fn a_status_that_is_not_resting_is_never_empty() {
    let mut lag = Vec::new();
    let mut busy_before_status = Vec::new();
    for c in captures() {
        let status = c.herdr_status.as_deref();
        for kind in CHECKED {
            let alone = check_claude(VERSION, &screen_only(&c, kind));
            let mut read = screen_only(&c, kind);
            read.herdr_status = status;
            let with = check_claude(VERSION, &read);
            if resting(status) {
                assert_eq!(with, alone, "line {} {}", c.line, kind.as_str());
            } else {
                assert!(!with.is_empty(), "line {} {}", c.line, kind.as_str());
                if alone.is_empty() {
                    lag.push((c.state.clone(), status.unwrap().to_string(), kind));
                }
            }
            if status == Some("idle") && alone == Verdict::NotEmpty(Reason::Busy) {
                busy_before_status.push((c.state.clone(), kind));
            }
        }
    }
    // herdr still said `working` after the turn had ended on screen: one frame each of four
    // turns that rest with an empty composer, on both reads (two more such frames rest with a
    // draft typed while the turn ran, which is not empty anyway)
    assert_eq!(lag.len(), 4 * 2, "{lag:?}");
    assert!(lag.iter().all(
        |(s, st, _)| st == "working" && (s == "idle-after-turn" || s == "idle-after-interrupt")
    ));
    // The other way round: right after the prompt was typed, herdr still said `idle` while the
    // screen already showed the turn (the spinner, with the UserPromptSubmit hooks running):
    // the first frame of four turns, both reads.
    assert_eq!(busy_before_status.len(), 4 * 2, "{busy_before_status:?}");
    assert!(busy_before_status
        .iter()
        .all(|(s, _)| s.starts_with("working")));
}

// ---------------------------------------------------------------------------------------------
// Start dialogs.

#[test]
fn start_dialog_names_exactly_the_trust_captures() {
    let mut trust = 0;
    for c in captures() {
        for kind in CHECKED {
            let got = start_dialog("claude", VERSION, &screen_only(&c, kind));
            if c.state == "trust" {
                assert_eq!(got, Some(StartDialog::Trust), "line {}", c.line);
                trust += 1;
            } else {
                assert_eq!(got, None, "line {} {}", c.line, c.state);
            }
            // 2.1.330's pattern, which wants "Enter to confirm · Esc to cancel", names none
            assert_eq!(
                start_dialog("claude", "2.1.330", &screen_only(&c, kind)),
                None,
                "line {}",
                c.line
            );
        }
        assert_eq!(
            start_dialog("claude", VERSION, &screen_only(&c, ReadKind::Visible)),
            None
        );
    }
    // both selections at both sizes, three byte-different screens each, on two reads
    assert_eq!(trust, 12 * 2);
    // and 2.1.351's pattern names none of 2.1.330's captures
    for c in load_file("claude", "claude-2.1.330.jsonl") {
        for kind in CHECKED {
            assert_eq!(
                start_dialog("claude", VERSION, &screen_only(&c, kind)),
                None
            );
        }
    }
}

#[test]
fn the_trust_dialog_must_be_whole_and_last() {
    let c = captures().into_iter().find(|c| c.state == "trust").unwrap();
    let t = c.reads[&ReadKind::Detection].clone();
    let read = |s: &str| start_dialog("claude", VERSION, &Read::new(ReadKind::Detection, s));
    assert_eq!(read(&t), Some(StartDialog::Trust));
    assert_eq!(read(&format!("{}\nmore\n", t.trim_end())), None);
    let without = |needle: &str| -> String {
        t.lines()
            .filter(|l| !l.contains(needle))
            .map(|l| format!("{l}\n"))
            .collect()
    };
    assert_eq!(read(&without("enter to confirm")), None);
    assert_eq!(read(&without("No, exit")), None);
    assert_eq!(read(&without("Yes, I trust")), None);
    // the other selection, and the 2.1.330 key hint, which this version does not draw
    let yes = t
        .replace(" ❯ No, exit", "   No, exit")
        .replace("   Yes, I trust this folder", " ❯ Yes, I trust this folder");
    assert_ne!(yes, t);
    assert_eq!(read(&yes), Some(StartDialog::Trust));
    let old = t.replace(
        "enter to confirm · esc to cancel",
        "Enter to confirm · Esc to cancel",
    );
    assert_ne!(old, t);
    assert_eq!(read(&old), None);
}

// ---------------------------------------------------------------------------------------------
// Fail closed.

#[test]
fn the_plain_visible_read_is_not_offered() {
    for c in captures() {
        let v = check_claude(VERSION, &screen_only(&c, ReadKind::Visible));
        assert!(
            matches!(
                v,
                Verdict::Unsupported(Unsupported::ReadKind {
                    read: ReadKind::Visible,
                    ..
                })
            ),
            "line {}: {v:?}",
            c.line
        );
    }
}

#[test]
fn plain_text_handed_in_as_the_ansi_read_is_refused() {
    for c in captures() {
        let ansi = c.reads[&ReadKind::VisibleAnsi].replace("\r\n", "\n");
        let plain = strip_sgr(&ansi).into_owned();
        for text in [plain.as_str(), c.reads[&ReadKind::Detection].as_str()] {
            assert_eq!(
                check_claude(VERSION, &Read::new(ReadKind::VisibleAnsi, text)),
                Verdict::Unsupported(Unsupported::NotAnsi),
                "line {}",
                c.line
            );
        }
    }
}

#[test]
fn only_the_tested_versions_have_a_set() {
    let c = captures()
        .into_iter()
        .find(|c| c.state == "idle-empty")
        .unwrap();
    let read = screen_only(&c, ReadKind::VisibleAnsi);
    assert_eq!(
        check_claude(VERSION, &read),
        Verdict::Empty {
            known_gap: Some(KnownGap::WhitespaceOnlyDraft)
        }
    );
    for v in [
        "2.1.350",
        "2.1.352",
        "2.1.351-beta",
        "2.1.351 (Claude Code)",
        "2.1.35",
        "2.1.3510",
        "v2.1.351",
    ] {
        assert!(!knows("claude", v), "{v}");
        assert_eq!(
            check_claude(v, &read),
            Verdict::Unsupported(Unsupported::UntestedVersion {
                harness: "claude".to_string(),
                version: v.to_string(),
            }),
            "{v}"
        );
        assert_eq!(start_dialog("claude", v, &read), None, "{v}");
    }
    for h in ["codex", "pi", "cursor"] {
        assert!(!knows(h, VERSION), "{h}");
        assert!(!check_builtin(h, VERSION, &read).is_empty(), "{h}");
    }
}

#[test]
fn the_labels_used_here_are_all_known() {
    for c in captures() {
        for kind in CHECKED {
            assert_ne!(expect("claude", &c.state, kind), Expect::Unsupported);
        }
    }
}

//! Claude Code 2.1.330.
//!
//! `tests/fixtures/claude-2.1.330.jsonl` holds the captures of the live run of 29 Nov in an
//! isolated herdr session, each with herdr's status read just before the three screen reads
//! (`visible_ansi`, `visible`, `detection`), sanitised one character for one. The built-in
//! 2.1.330 set is the 2.1.325 set with the
//! version changed, because every capture below gets the right verdict with it. The tests:
//!
//! - the 2.1.330 composer and start-dialog sets are the 2.1.325 ones;
//! - labels: every capture, both checked reads, judged on the screen alone against its state
//!   label (`common::expect`, the same labels as 2.1.325): 0 false positives, 0 false negatives,
//!   0 wrong reasons, the spaces-only draft accepted only with its named gap;
//! - with herdr's status as recorded: a status that is not resting is never `Empty`, and the
//!   captures where status and screen disagree are the ones named here;
//! - start dialogs: `Trust` on exactly the trust captures, on both reads;
//! - fail closed: the plain visible read, the SGR-stripped ANSI read and the versions next to
//!   2.1.330 are `Unsupported`.

mod common;

use std::collections::BTreeMap;

use common::{expect, judge, load_file, Capture, Expect, Outcome};
use herd_composer::{
    builtin, check_builtin, check_claude, knows, start_dialog, strip_sgr, KnownGap, Read, ReadKind,
    Reason, StartDialog, Unsupported, Verdict,
};

const VERSION: &str = "2.1.330";
const FILE: &str = "claude-2.1.330.jsonl";
const CHECKED: [ReadKind; 2] = [ReadKind::VisibleAnsi, ReadKind::Detection];

fn captures() -> Vec<Capture> {
    let cs = load_file("claude", FILE);
    for c in &cs {
        assert_eq!(c.source, "runner", "line {}", c.line);
        // every capture has all three reads (unlike 2.1.325's, which had no plain read)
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

// ---------------------------------------------------------------------------------------------
// The sets.

#[test]
fn the_2_1_330_set_is_the_2_1_325_set() {
    let new = builtin("claude", VERSION).expect("a built-in 2.1.330 set");
    let mut old = builtin("claude", "2.1.325").expect("the built-in 2.1.325 set");
    old.version = VERSION.to_string();
    assert_eq!(new, old);
    assert!(knows("claude", VERSION));
    assert!(knows("claude", " 2.1.330\n"));
    assert!(knows("claude", "2.1.325"), "the older version stays tested");
}

#[test]
fn both_versions_give_the_same_verdict_on_both_fixtures() {
    let mut n = 0;
    for file in ["claude-2.1.325.jsonl", FILE] {
        for c in load_file("claude", file) {
            for (kind, text) in &c.reads {
                let read = Read::new(*kind, text);
                assert_eq!(
                    check_claude("2.1.325", &read),
                    check_claude(VERSION, &read),
                    "{file} line {} {}",
                    c.line,
                    kind.as_str()
                );
                assert_eq!(
                    start_dialog("claude", "2.1.325", &read),
                    start_dialog("claude", VERSION, &read),
                    "{file} line {} {}",
                    c.line,
                    kind.as_str()
                );
                n += 1;
            }
        }
    }
    // 2.1.325: 267 captures with the SGR-stripped stand-in of the visible read where the
    // capture had none; 2.1.330: 157 captures with all three reads
    assert_eq!(n, 797 + 157 * 3);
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
    // resting screens: 40 with an empty composer, 8 with a dim hint (Empty on the ANSI read
    // only), 4 with only spaces typed (the named gap)
    assert_eq!(ansi_empty, 40 + 8 + 4);
    assert_eq!(empty, ansi_empty + 40 + 4);
}

#[test]
fn the_states_cover_what_2_1_325_covered_at_two_sizes() {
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
        "idle-after-deny",
        "idle-after-plan-reject",
        "idle-unsent",
        "idle-unsent-long",
        "idle-unsent-spaces",
        "idle-unsent-bang",
        "slash-menu",
        "working",
        "blocked",
        "plan-dialog",
    ] {
        assert_eq!(sizes(state), ["120x40", "57x38"], "{state}");
    }
    for state in [
        "idle-after-clear",
        "idle-after-ctrl-u",
        "idle-resumed",
        "idle-unsent-at",
        "idle-unsent-slash-esc",
        "working-auto",
        "working-queued",
        "working-unsent",
        "dead-after-exit",
        "dead-after-kill",
    ] {
        assert_eq!(sizes(state).len(), 1, "{state}");
    }
    assert_eq!(cs.len(), 157);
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
    // herdr still said `working` after the turn had ended on screen: one frame each of turns
    // 1, 3 and 4 (turn 2 rests with the draft typed while it ran; turn 5's such frame is left
    // out of the fixture, its reads were torn by the end of the turn)
    assert_eq!(lag.len(), 3 * 2, "{lag:?}");
    assert!(lag
        .iter()
        .all(|(s, st, _)| s == "idle-after-turn" && st == "working"));
    // The other way round: right after `agent prompt` returned, herdr still said `idle` while
    // the screen already showed the turn (the spinner, with the UserPromptSubmit hooks
    // running): turns 1, 4 and 5, both reads. And the screens after `/exit` and `kill -9`,
    // whose spinner or killed-job line was left on screen.
    let working: Vec<_> = busy_before_status
        .iter()
        .filter(|(s, _)| s.starts_with("working"))
        .collect();
    assert_eq!(working.len(), 3 * 2, "{busy_before_status:?}");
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
        }
        // the plain visible read has no tested start-dialog pattern
        assert_eq!(
            start_dialog("claude", VERSION, &screen_only(&c, ReadKind::Visible)),
            None
        );
    }
    // both selections at both sizes, three byte-different screens each, on two reads
    assert_eq!(trust, 12 * 2);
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
        "2.1.329",
        "2.1.331",
        "2.1.330-beta",
        "2.1.330 (Claude Code)",
        "2.1.33",
        "2.1.3300",
        "v2.1.330",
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
    // another harness's id with this version
    for h in ["codex", "pi", "cursor"] {
        assert!(!knows(h, VERSION), "{h}");
        assert!(!check_builtin(h, VERSION, &read).is_empty(), "{h}");
    }
}

#[test]
fn the_labels_used_here_are_all_known() {
    // every state of the fixture has an expectation for both checked reads (a new label
    // without one would panic in `expect`), and none of them is `Unsupported`
    for c in captures() {
        for kind in CHECKED {
            assert_ne!(expect("claude", &c.state, kind), Expect::Unsupported);
        }
    }
}

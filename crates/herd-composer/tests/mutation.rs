//! Mutation check: break each pattern once and show that a fixture test fails.
//!
//! "Labels" means the label-based fixture evaluation (tests/fixtures.rs) finds a false positive
//! or a false negative. "Prototype" means the comparison with the Python prototypes' recorded
//! results (tests/parity.rs) finds a difference. "Edges" means a hand-made screen's check-level
//! expectation (`common::hand::edges`, asserted in tests/hand_made.rs) no longer holds. Run with
//! `-- --nocapture` for the table.
//!
//! The two checks in which Claude 2.1.351's set differs from 2.1.330's are at the end: each is put
//! back to its 2.1.330 text, and screens built from the 2.1.351 captures catch it.

mod common;

use std::collections::{BTreeSet, HashMap};
use std::fs;

use common::{evaluate_set, fixture_dir, load, read_of, Outcome};
use herd_composer::{
    check_claude, check_with, strip_sgr, CompiledSet, Matcher, PatternSet, Read, ReadKind, Reason,
    Verdict,
};
use serde_json::Value;

#[derive(Clone, Copy, Debug)]
enum Part {
    Regex,
    Top,
    Line,
    Bottom,
    Forbid,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kill {
    /// must be caught by the label-based fixture test
    Labels,
    /// shadowed on every capture by a stricter check; must be caught by the prototype comparison
    Prototype,
    /// not constrained by any capture; must be caught by a hand-made edge
    Edges,
    /// recorded, not required
    Info,
}

struct Mutation {
    harness: &'static str,
    check: &'static str,
    part: Part,
    from: &'static str,
    to: &'static str,
    what: &'static str,
    kill: Kill,
}

const MUTATIONS: &[Mutation] = &[
    // ---- Claude Code
    Mutation {
        harness: "claude",
        check: "P_ANSI",
        part: Part::Line,
        from: r"[ \t]*$",
        to: r"[ \t]*",
        what: "drop the end anchor of the composer line",
        kill: Kill::Labels,
    },
    Mutation {
        harness: "claude",
        check: "P_ANSI",
        part: Part::Line,
        from: r"^(?:\x1b\[0m)*❯",
        to: r"^(?:\x1b\[[0-9;]*m)*❯",
        what: "widen the reset-only class before ❯ to any SGR",
        // BUSY on the ANSI read now also rejects the working-queued captures this used to
        // let through, so the captures catch it only at the check level
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "P_ANSI",
        part: Part::Line,
        from: r"[^\x1b\n]*\x1b\[0m)?",
        to: r"[^\n]*\x1b\[0m)?",
        what: "widen the dim hint class to any text",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "P_ANSI",
        part: Part::Top,
        from: r"^(?:",
        to: r"(?:",
        what: "drop the start anchor of the top rule",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "P_ANSI",
        part: Part::Bottom,
        from: r"─{8,}(?:\x1b\[[0-9;]*m)*[ \t]*",
        to: r"─{8,}[ \t]*",
        what: "narrow the bottom rule: no SGR after it",
        kill: Kill::Labels,
    },
    Mutation {
        harness: "claude",
        check: "P_ANSI",
        part: Part::Forbid,
        from: r"─{8}",
        to: r"─{8}x",
        what: "footer may contain a rule line",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "P_TEXT",
        part: Part::Line,
        from: r"[ \t]*$",
        to: r"[ \t]*",
        what: "drop the end anchor of the composer line",
        kill: Kill::Labels,
    },
    Mutation {
        harness: "claude",
        check: "P_TEXT",
        part: Part::Line,
        from: r"[\xa0 ]?",
        to: r"[^\n]?",
        what: "widen the NBSP-or-space class",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "P_TEXT",
        part: Part::Forbid,
        from: r"─{8}",
        to: r"─{8}x",
        what: "footer may contain a rule line",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "BUSY",
        part: Part::Regex,
        from: r"|esc to interr",
        to: r"",
        what: "drop the footer-hint alternative",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "BUSY",
        part: Part::Regex,
        from: r"(?m)^[✢✳✶✻✽·*] \S[^\n]*…(?: |\s*$)|",
        to: r"(?m)",
        what: "drop the spinner-line alternative",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "BUSY",
        part: Part::Regex,
        from: r"[✢✳✶✻✽·*] \S",
        to: r"\S \S",
        what: "widen the spinner class to any character",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "BUSY",
        part: Part::Regex,
        from: r"|esc to interr",
        to: r"|esc",
        what: "widen the footer hint to any \"esc\"",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "BUSY",
        part: Part::Regex,
        from: r"(?m)^[",
        to: r"(?m)[",
        what: "drop the start anchor of the spinner line",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "BUSY",
        part: Part::Regex,
        from: r"[✢✳✶✻✽·*]",
        to: r"[✢]",
        what: "narrow the spinner class",
        kill: Kill::Prototype,
    },
    Mutation {
        harness: "claude",
        check: "BUSY",
        part: Part::Regex,
        from: r"[^\n]*…(?:",
        to: r"[^\n]*.(?:",
        what: "widen the ellipsis to any character",
        kill: Kill::Labels,
    },
    Mutation {
        harness: "claude",
        check: "claude_dialog_below",
        part: Part::Regex,
        from: r"[ \t]+❯ [^/…\s]|",
        to: r"",
        what: "drop the selection-cursor alternative",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "claude_dialog_below",
        part: Part::Regex,
        from: r"|[ \t]*[╭╰│┌└]",
        to: r"",
        what: "drop the box-edge alternative",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "claude",
        check: "claude_dialog_below",
        part: Part::Regex,
        from: r"(?m)^─{8,}[^\n]*\n❯[^\n]*\n─{8,}[^\n]*\n(?:[^\n]*\n)*?(?:",
        to: r"(?m)^(?:",
        what: "look at the whole screen, not only below the box",
        kill: Kill::Edges,
    },
    // ---- Codex
    Mutation {
        harness: "codex",
        check: "codex_ansi",
        part: Part::Regex,
        from: r" \x1b\[0m\x1b\[2m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?Ask Codex to do anything\x1b\[0m",
        to: r" (?:\x1b\[0m\x1b\[2m)?(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?Ask Codex to do anything(?:\x1b\[0m)?",
        what: "make the dim placeholder's SGR codes optional",
        kill: Kill::Labels,
    },
    Mutation {
        harness: "codex",
        check: "codex_ansi",
        part: Part::Regex,
        from: r"\s*\z",
        to: r"\s*",
        what: "drop the end anchor",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "codex",
        check: "codex_plain",
        part: Part::Regex,
        from: r"(?m)^› Ask",
        to: r"(?m)› Ask",
        what: "drop the start anchor",
        kill: Kill::Prototype,
    },
    Mutation {
        harness: "codex",
        check: "codex_plain",
        part: Part::Regex,
        from: r"\n[ \t]*\n  \S",
        to: r"\n[^\n]*\n  \S",
        what: "widen the blank line under the composer",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "codex",
        check: "codex_busy",
        part: Part::Regex,
        from: r"^[•◦] ",
        to: r"^[◦] ",
        what: "narrow the bullet class",
        kill: Kill::Labels,
    },
    Mutation {
        harness: "codex",
        check: "codex_prompt_just_sent",
        part: Part::Regex,
        from: r"(?:(?:\x1b\[[0-9;]*m)*  [^\n]*\n)*",
        to: r"(?:(?:\x1b\[[0-9;]*m)*   [^\n]*\n)*",
        what: "narrow the continuation-line indent",
        kill: Kill::Labels,
    },
    // ---- Pi
    Mutation {
        harness: "pi",
        check: "pi_detection",
        part: Part::Regex,
        from: r"\n[ \t]*\n─{10,}",
        to: r"\n[^\n]*\n─{10,}",
        what: "widen the blank composer line to any text",
        kill: Kill::Labels,
    },
    Mutation {
        harness: "pi",
        check: "pi_detection",
        part: Part::Regex,
        from: r"\s*\z",
        to: r"\s*",
        what: "drop the end anchor",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "pi",
        check: "pi_ansi",
        part: Part::Regex,
        from: r"\n\x1b\[0m\x1b\[7m \x1b\[0m *\n",
        to: r"\n[^\n]*\x1b\[7m \x1b\[0m *\n",
        what: "allow text left of the cursor cell",
        kill: Kill::Labels,
    },
    Mutation {
        harness: "pi",
        check: "pi_ansi",
        part: Part::Regex,
        from: r"^(?:\x1b",
        to: r"(?:\x1b",
        what: "drop the start anchor",
        // pi_working now rejects the working screens this used to let through
        kill: Kill::Prototype,
    },
    Mutation {
        harness: "pi",
        check: "pi_working",
        part: Part::Regex,
        from: r"Working",
        to: r"Wrking",
        what: "misspell the Working rule",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "pi",
        check: "pi_dialog_below",
        part: Part::Regex,
        from: r"↑↓ navigate",
        to: r"↑↓ navigatex",
        what: "misspell the dialog key hint",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "pi",
        check: "pi_menu_below",
        part: Part::Regex,
        from: r"[ \t]*→ \S|",
        to: r"",
        what: "drop the arrow-cursor alternative",
        kill: Kill::Edges,
    },
    Mutation {
        harness: "pi",
        check: "pi_menu_below",
        part: Part::Regex,
        from: r"(?m)^─{10,}[ \t]*\n[ \t]*\n─{10,}[ \t]*\n(?:[^\n]*\n)*?(?:",
        to: r"(?m)^(?:",
        what: "look at the whole screen, not only below the box",
        kill: Kill::Edges,
    },
];

fn mutate(m: &Mutation) -> PatternSet {
    let mut set = common::builtin_set(m.harness);
    let mut changed = 0;
    for r in &mut set.reads {
        for c in r
            .empty
            .iter_mut()
            .chain(r.busy.iter_mut().map(|b| &mut b.check))
            .filter(|c| c.name == m.check)
        {
            let slot = match (&mut c.matcher, m.part) {
                (Matcher::Regex(s), Part::Regex) => s,
                (Matcher::Box(b), Part::Top) => &mut b.top,
                (Matcher::Box(b), Part::Line) => &mut b.line,
                (Matcher::Box(b), Part::Bottom) => &mut b.bottom,
                (Matcher::Box(b), Part::Forbid) => &mut b.footer_forbid,
                _ => panic!("{}: part {:?} does not fit", m.check, m.part),
            };
            assert!(
                slot.contains(m.from),
                "{} {:?}: {:?} not in {:?}",
                m.check,
                m.part,
                m.from,
                slot
            );
            *slot = slot.replacen(m.from, m.to, 1);
            changed += 1;
        }
    }
    assert!(changed > 0, "{}: no check changed", m.check);
    set
}

/// Differences between the mutated check and the prototypes' recorded result for that check.
fn prototype_differences(set: &PatternSet, check: &str) -> usize {
    let compiled = CompiledSet::new(set).unwrap();
    let file = common::FILES
        .iter()
        .find(|(h, _)| *h == set.harness)
        .unwrap()
        .1;
    let caps: HashMap<usize, common::Capture> = load(
        common::FILES
            .iter()
            .find(|(h, _)| *h == set.harness)
            .unwrap()
            .0,
    )
    .into_iter()
    .map(|c| (c.line, c))
    .collect();
    let golden = fs::read_to_string(fixture_dir().join("prototype-results.jsonl")).unwrap();
    let mut diffs = 0;
    for l in golden.lines() {
        let g: Value = serde_json::from_str(l).unwrap();
        if g["file"] != file {
            continue;
        }
        let Some(want) = g["checks"].get(check).and_then(Value::as_bool) else {
            continue;
        };
        let kind = ReadKind::parse(g["read"].as_str().unwrap()).unwrap();
        if !compiled.read_kinds().contains(&kind) {
            continue;
        }
        let c = &caps[&(g["line"].as_u64().unwrap() as usize)];
        let ex = compiled.explain(&read_of(c, kind, &c.reads[&kind]));
        let got = ex
            .empty
            .iter()
            .chain(ex.busy.iter())
            .find(|(n, _)| n == check)
            .map(|(_, m)| *m);
        diffs += (got != Some(want)) as usize;
    }
    diffs
}

/// Hand-made edges of the mutated check that no longer hold.
fn broken_edges(set: &PatternSet, check: &str) -> Vec<&'static str> {
    let compiled = CompiledSet::new(set).unwrap();
    common::hand::edges()
        .into_iter()
        .filter(|e| e.harness == set.harness && e.check == check)
        .filter(|e| {
            let read = if e.harness == "codex" {
                Read::new(e.read, &e.text).with_status("done")
            } else {
                Read::new(e.read, &e.text)
            };
            let ex = compiled.explain(&read);
            let got = ex
                .empty
                .iter()
                .chain(ex.busy.iter())
                .find(|(n, _)| n == check)
                .map(|(_, m)| *m);
            got != Some(e.matches)
        })
        .map(|e| e.what)
        .collect()
}

#[test]
fn every_pattern_has_a_mutation_a_fixture_test_catches() {
    println!(
        "\n{:<8} {:<23} {:<48} {:>3} {:>3} {:>5} {:>5}  caught by states / edges",
        "harness", "check", "mutation", "FP", "FN", "proto", "edges"
    );
    let mut failures = Vec::new();
    let mut covered: BTreeSet<(&str, &str)> = BTreeSet::new();
    for m in MUTATIONS {
        let set = mutate(m);
        let rows = evaluate_set(&set).expect("mutated set still compiles");
        let fp: Vec<_> = rows
            .iter()
            .filter(|r| r.outcome == Outcome::FalsePositive)
            .collect();
        let fneg: Vec<_> = rows
            .iter()
            .filter(|r| r.outcome == Outcome::FalseNegative)
            .collect();
        let proto = prototype_differences(&set, m.check);
        let edges = broken_edges(&set, m.check);
        let mut states: BTreeSet<String> = fp
            .iter()
            .chain(fneg.iter())
            .map(|r| format!("{}:{}", r.state, r.read.as_str()))
            .collect();
        states.extend(edges.iter().map(|e| format!("edge \"{e}\"")));
        let shown: Vec<String> = states.iter().take(4).cloned().collect();
        println!(
            "{:<8} {:<23} {:<48} {:>3} {:>3} {:>5} {:>5}  {}{}",
            m.harness,
            m.check,
            m.what,
            fp.len(),
            fneg.len(),
            proto,
            edges.len(),
            shown.join(", "),
            if states.len() > 4 { ", ..." } else { "" }
        );
        let by_labels = !fp.is_empty() || !fneg.is_empty();
        match m.kill {
            Kill::Labels if !by_labels => {
                failures.push(format!("{} {}: not caught by labels", m.check, m.what))
            }
            Kill::Prototype if proto == 0 => failures.push(format!(
                "{} {}: not caught by the prototype comparison",
                m.check, m.what
            )),
            Kill::Edges if edges.is_empty() => failures.push(format!(
                "{} {}: not caught by a hand-made edge",
                m.check, m.what
            )),
            _ => {}
        }
        if m.kill != Kill::Info {
            covered.insert((m.harness, m.check));
        }
    }
    // every empty and busy check of every built-in set has a required mutation; Cursor's set
    // has its own fixture and its mutations in tests/cursor.rs (`every_mutation_is_caught`)
    for set in herd_composer::builtin_sets() {
        if set.harness == "cursor" {
            continue;
        }
        for r in &set.reads {
            for c in r.empty.iter().chain(r.busy.iter().map(|b| &b.check)) {
                let key = (
                    common::FILES
                        .iter()
                        .find(|(h, _)| *h == set.harness)
                        .unwrap()
                        .0,
                    MUTATIONS
                        .iter()
                        .find(|m| m.check == c.name)
                        .map_or("", |m| m.check),
                );
                assert!(
                    covered.contains(&key),
                    "{} {} has no required mutation",
                    set.harness,
                    c.name
                );
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

// ---- Claude Code 2.1.351: the two checks that differ from 2.1.330, each put back to its 2.1.330
// text. No capture tells the two apart (`claude_2_1_351.rs`: both sets give the same verdicts on
// both fixtures): every working screen also shows the spinner line, and no dialog was drawn
// under an empty composer. So the screens that catch them are built from the 2.1.351 captures.

fn claude_2_1_351() -> Vec<common::Capture> {
    common::load_file("claude", "claude-2.1.351.jsonl")
}

fn claude_2_1_351_undone(change: usize) -> PatternSet {
    let set = herd_composer::builtin("claude", "2.1.351").unwrap();
    let (now, before) = common::CLAUDE_2_1_351_CHANGES[change];
    common::replaced(&set, now, before)
}

/// A working capture's ANSI read without the other signs of a turn: the spinner lines and the
/// footer's "esc to interrupt" are gone, the grey `❯` stays.
fn without_spinner(ansi: &str) -> String {
    ansi.lines()
        .filter(|l| {
            let plain = strip_sgr(l);
            !(plain.contains('…') && plain.chars().nth(1) == Some(' '))
        })
        .map(|l| l.replace("esc to interrupt", "? for shortcuts "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn claude_2_1_351_the_working_prompt_alone_is_busy() {
    let undone = claude_2_1_351_undone(0);
    let grey = format!("\x1b[38;2;{}\u{a0}", common::CLAUDE_2_1_351_CHANGES[0].0);
    let (mut n, mut hint) = (0, 0);
    for c in claude_2_1_351()
        .into_iter()
        .filter(|c| c.state.starts_with("working"))
    {
        let ansi = &c.reads[&ReadKind::VisibleAnsi];
        if !ansi.contains(&grey) {
            // a queued prompt's first frame: the composer's `❯` in the default colour with the
            // dim hint "Press up to edit queued messages"; only `BUSY` refuses it
            assert_eq!(c.state, "working-queued", "line {}", c.line);
            assert!(strip_sgr(ansi).contains("Press up to edit queued messages"));
            hint += 1;
            continue;
        }
        let text = without_spinner(ansi);
        assert!(
            !strip_sgr(&text).contains("esc to interr"),
            "line {}",
            c.line
        );
        let read = Read::new(ReadKind::VisibleAnsi, &text);
        assert_eq!(
            check_claude("2.1.351", &read),
            Verdict::NotEmpty(Reason::Busy),
            "line {} {}",
            c.line,
            c.state
        );
        // with 2.1.330's colour the screen is still refused, but not as a running turn
        let v = check_with(&undone, "claude", "2.1.351", &read);
        assert!(!v.is_empty(), "line {}", c.line);
        assert_ne!(v, Verdict::NotEmpty(Reason::Busy), "line {}", c.line);
        n += 1;
    }
    // working, working-auto, working-queued, working-unsent at both sizes
    assert_eq!((n, hint), (10 + 8 + 4 + 6 + 2 + 4 + 4, 1));
}

#[test]
fn claude_2_1_351_a_lower_case_dialog_hint_below_an_empty_composer_is_a_dialog() {
    let undone = claude_2_1_351_undone(1);
    let mut n = 0;
    for c in claude_2_1_351()
        .into_iter()
        .filter(|c| c.state == "idle-empty")
    {
        for kind in [ReadKind::VisibleAnsi, ReadKind::Detection] {
            let screen = c.reads[&kind].trim_end().to_string();
            for hint in [" enter to confirm · esc to cancel", " Esc to cancel"] {
                let text = format!("{screen}\n{hint}\n");
                let read = Read::new(kind, &text);
                assert_eq!(
                    check_claude("2.1.351", &read),
                    Verdict::NotEmpty(Reason::Dialog),
                    "line {} {} {hint:?}",
                    c.line,
                    kind.as_str()
                );
                // 2.1.330's words see only the capitalised hint
                let lower = hint.starts_with(" enter");
                assert_eq!(
                    check_with(&undone, "claude", "2.1.351", &read).is_empty(),
                    lower,
                    "line {} {} {hint:?}",
                    c.line,
                    kind.as_str()
                );
            }
            n += 1;
        }
    }
    assert_eq!(n, 6 * 2);
}

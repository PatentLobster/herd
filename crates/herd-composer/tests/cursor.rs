//! Cursor's `cursor-agent` 2026.09.02-c22c1a3.
//!
//! `tests/fixtures/cursor-2026.09.02-c22c1a3.jsonl` holds the 52 captures of the live run of
//! 29 Nov (sanitised one character for one), each with
//! herdr's status read just before. The tests here, in the style of `fixtures.rs`, `parity.rs`
//! and `mutation.rs`:
//!
//! - labels: every capture judged empty by its state is `Empty`, every other capture is not;
//! - the prototype: every check and every verdict equals what the Python prototype
//!   (`tests/prototypes/cursor_composer_check.py`) recorded in
//!   `cursor-prototype-results.jsonl`, and the prototype still gives that output when python3
//!   is there;
//! - hand-made edges for what no capture constrains, at check level;
//! - fail closed: other versions (the newer `agent` build too), no status, other read kinds,
//!   plain text handed in as the ANSI read;
//! - mutations: each broken pattern is caught by the labels, the prototype or an edge.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use herd_composer::{
    check_builtin, check_cursor, knows, strip_sgr, CompiledSet, Matcher, PatternSet, Read,
    ReadKind, Reason, Unsupported, Verdict,
};
use serde_json::Value;

const VERSION: &str = "2026.09.02-c22c1a3";

struct Capture {
    line: usize,
    state: String,
    size: String,
    status: Option<String>,
    ansi: String,
    visible: String,
    detection: String,
}

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn captures() -> Vec<Capture> {
    fixture("cursor-2026.09.02-c22c1a3.jsonl")
        .lines()
        .enumerate()
        .map(|(line, l)| {
            let v: Value = serde_json::from_str(l).expect("fixture line is JSON");
            let s = |k: &str| v[k].as_str().map(str::to_string);
            assert_eq!(s("source").as_deref(), Some("runner"));
            Capture {
                line,
                state: s("state").unwrap(),
                size: s("size").unwrap(),
                status: s("herdr_status"),
                ansi: s("visible_ansi").unwrap(),
                visible: s("visible").unwrap(),
                detection: s("detection").unwrap(),
            }
        })
        .collect()
}

/// The states whose screen shows a resting agent with an empty composer.
fn expected_empty(state: &str) -> bool {
    matches!(state, "idle-empty" | "idle-after-turn" | "idle-resumed")
}

fn read<'a>(c: &'a Capture) -> Read<'a> {
    let r = Read::new(ReadKind::VisibleAnsi, &c.ansi);
    match &c.status {
        Some(s) => r.with_status(s),
        None => r,
    }
}

fn set() -> PatternSet {
    herd_composer::builtin("cursor", VERSION).expect("the built-in Cursor set")
}

/// The first idle screen of a fresh start (placeholder "Plan, search, build anything").
fn fresh_idle() -> String {
    captures()
        .into_iter()
        .find(|c| c.state == "idle-empty")
        .unwrap()
        .ansi
}

/// The first idle screen after a turn (placeholder "Add a follow-up").
fn after_turn_idle() -> String {
    captures()
        .into_iter()
        .find(|c| c.state == "idle-after-turn")
        .unwrap()
        .ansi
}

fn lines(s: &str) -> Vec<String> {
    s.replace("\r\n", "\n")
        .split('\n')
        .map(str::to_string)
        .collect()
}

/// The index of the composer line (the line after the last top rule).
fn composer_at(ls: &[String]) -> usize {
    ls.iter().rposition(|l| l.contains("▄▄▄▄▄▄▄▄▄▄")).unwrap() + 1
}

// ---------------------------------------------------------------------------------------------
// Labels.

#[test]
fn every_capture_gets_the_verdict_its_state_says() {
    let mut fp = Vec::new();
    let mut fn_ = Vec::new();
    let mut empty = 0;
    for c in captures() {
        let v = check_cursor(VERSION, &read(&c));
        match (expected_empty(&c.state), v.is_empty()) {
            (true, false) => fn_.push(format!("{} {} {:?}: {v:?}", c.line, c.state, c.status)),
            (false, true) => fp.push(format!("{} {} {:?}", c.line, c.state, c.status)),
            (true, true) => {
                empty += 1;
                assert_eq!(v.known_gap(), None, "line {}", c.line);
            }
            _ => {}
        }
    }
    assert!(fp.is_empty(), "false positives: {fp:#?}");
    assert!(fn_.is_empty(), "false negatives: {fn_:#?}");
    // 11 fresh, 8 after a turn, 2 resumed; at 120x40, 62x40 and two panes that did not redraw
    assert_eq!(empty, 21);
}

#[test]
fn the_reasons_name_what_is_in_the_way() {
    for c in captures() {
        let v = check_cursor(VERSION, &read(&c));
        let want = match c.state.as_str() {
            s if expected_empty(s) => continue,
            "working" => Verdict::NotEmpty(Reason::Busy),
            "slash-menu" => Verdict::NotEmpty(Reason::Menu),
            "idle-unsent"
            | "idle-unsent-long"
            | "idle-unsent-spaces"
            | "idle-unsent-lookalike"
            | "at-menu" => Verdict::NotEmpty(Reason::UnsentText),
            // the shell is back: herdr lists no agent, so there is no status
            "after-quit" | "dead-after-exit" => Verdict::Unsupported(Unsupported::StatusRequired),
            other => panic!("no expectation for state {other}"),
        };
        assert_eq!(v, want, "line {} {}", c.line, c.state);
    }
}

#[test]
fn the_screens_after_quit_are_not_empty_whatever_the_status() {
    // The last frame stays above the shell prompt. Even with a resting status the shell line
    // after the footer keeps the pattern from matching.
    for c in captures()
        .iter()
        .filter(|c| c.state == "after-quit" || c.state == "dead-after-exit")
    {
        for status in ["idle", "done"] {
            let v = check_cursor(
                VERSION,
                &Read::new(ReadKind::VisibleAnsi, &c.ansi).with_status(status),
            );
            assert!(!v.is_empty(), "line {} {status}: {v:?}", c.line);
        }
    }
}

#[test]
fn the_captures_cover_both_placeholders_three_sizes_and_both_resting_statuses() {
    let cs = captures();
    let empties: Vec<&Capture> = cs.iter().filter(|c| expected_empty(&c.state)).collect();
    let has = |needle: &str| empties.iter().any(|c| strip_sgr(&c.ansi).contains(needle));
    assert!(has("→ Plan, search, build anything"));
    assert!(has("→ Add a follow-up"));
    for size in ["120x40", "62x40"] {
        assert!(empties.iter().any(|c| c.size == size), "{size}");
    }
    for status in ["idle", "done"] {
        assert!(
            empties.iter().any(|c| c.status.as_deref() == Some(status)),
            "{status}"
        );
    }
    // the narrow pane wraps the folder line: three footer lines
    assert!(empties.iter().any(|c| {
        let ls = lines(&c.ansi);
        let at = composer_at(&ls);
        ls[at + 2..].iter().filter(|l| !l.trim().is_empty()).count() == 3
    }));
}

// ---------------------------------------------------------------------------------------------
// The prototype.

fn golden() -> Vec<Value> {
    fixture("cursor-prototype-results.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Every difference between a compiled set and the recorded prototype results, per check and per
/// verdict.
fn proto_differences(compiled: &CompiledSet) -> Vec<String> {
    let cs = captures();
    let g = golden();
    assert_eq!(g.len(), cs.len(), "the golden file covers every capture");
    let mut out = Vec::new();
    for (c, g) in cs.iter().zip(&g) {
        assert_eq!(g["line"].as_u64(), Some(c.line as u64));
        let ex = compiled.explain(&read(c));
        let rust: std::collections::HashMap<&str, bool> = ex
            .empty
            .iter()
            .chain(ex.busy.iter())
            .map(|(n, m)| (n.as_str(), *m))
            .collect();
        for (name, want) in g["checks"].as_object().unwrap() {
            let got = rust.get(name.as_str()).copied();
            if got != want.as_bool() {
                out.push(format!(
                    "line {} {name}: python {want}, rust {got:?}",
                    c.line
                ));
            }
        }
        let py = g["empty"].as_bool().unwrap();
        if ex.verdict.is_empty() != py {
            out.push(format!(
                "line {}: python empty={py}, rust {:?}",
                c.line, ex.verdict
            ));
        }
    }
    out
}

#[test]
fn the_port_agrees_with_the_prototype_on_every_capture() {
    let d = proto_differences(&CompiledSet::new(&set()).unwrap());
    assert!(d.is_empty(), "{d:#?}");
}

#[test]
fn the_python_prototype_still_gives_the_recorded_results() {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/python/cursor_reference.py");
    let out = match Command::new("python3").arg("-I").arg(&script).output() {
        Ok(o) => o,
        Err(e) => {
            println!("SKIPPED: python3 not runnable ({e})");
            return;
        }
    };
    if out.status.code() == Some(77) {
        println!("SKIPPED: {}", String::from_utf8_lossy(&out.stderr).trim());
        return;
    }
    assert!(
        out.status.success(),
        "cursor_reference.py failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        fixture("cursor-prototype-results.jsonl")
    );
}

// ---------------------------------------------------------------------------------------------
// Hand-made edges: (name, screen, status, check, expected match of that check, expected verdict
// is empty). Each starts from a captured screen and changes one thing.

struct Edge {
    name: &'static str,
    screen: String,
    check: &'static str,
    matches: bool,
    empty: bool,
}

fn edit(base: &str, f: impl FnOnce(&mut Vec<String>, usize)) -> String {
    let mut ls = lines(base);
    let at = composer_at(&ls);
    f(&mut ls, at);
    ls.join("\n")
}

fn edges() -> Vec<Edge> {
    let fresh = fresh_idle();
    let turn = after_turn_idle();
    // A captured working composer line: the placeholder and, at its end, the stop hint.
    let working_line = captures()
        .into_iter()
        .find_map(|c| {
            let ls = lines(&c.ansi);
            ls.iter().find(|l| l.contains("ctrl+c to st")).cloned()
        })
        .unwrap();
    vec![
        Edge {
            name: "the captured idle screen",
            screen: fresh.clone(),
            check: "cursor_ansi",
            matches: true,
            empty: true,
        },
        Edge {
            name: "the stop hint on the composer line",
            screen: edit(&turn, |ls, at| ls[at] = working_line.clone()),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "the stop hint alone",
            screen: edit(&turn, |ls, at| ls[at] = working_line.clone()),
            check: "cursor_stop_hint",
            matches: true,
            empty: false,
        },
        Edge {
            name: "a spinner line above an empty composer",
            screen: edit(&turn, |ls, at| {
                ls.insert(
                    at - 1,
                    " \x1b[0m\x1b[38;5;2m⠰⠰\x1b[0m \x1b[0m\x1b[1mComposing\x1b[0m".into(),
                )
            }),
            check: "cursor_spinner",
            matches: true,
            empty: false,
        },
        Edge {
            name: "a spinner frame of blank Braille cells",
            screen: edit(&turn, |ls, at| {
                ls.insert(
                    at - 1,
                    " \x1b[0m\x1b[38;5;2m⠀⠀\x1b[0m \x1b[0m\x1b[1mThinking\x1b[0m".into(),
                )
            }),
            check: "cursor_spinner",
            matches: true,
            empty: false,
        },
        Edge {
            name: "a task count as the first footer line",
            screen: edit(&turn, |ls, at| {
                ls.insert(at + 2, "  \x1b[0m\x1b[38;5;4m1 task\x1b[0m".into())
            }),
            check: "cursor_tasks",
            matches: true,
            empty: false,
        },
        Edge {
            name: "the task count line still fits the footer of the empty pattern",
            screen: edit(&turn, |ls, at| {
                ls.insert(at + 2, "  \x1b[0m\x1b[38;5;4m1 task\x1b[0m".into())
            }),
            check: "cursor_ansi",
            matches: true,
            empty: false,
        },
        Edge {
            name: "herdr's approval words above an empty composer",
            screen: edit(&fresh, |ls, at| {
                ls.insert(at - 2, "  Run this command?  Run (once) (y)".into())
            }),
            check: "cursor_approval",
            matches: true,
            empty: false,
        },
        Edge {
            name: "herdr's skip words above an empty composer",
            screen: edit(&fresh, |ls, at| {
                ls.insert(at - 2, "  Skip (esc or n)".into())
            }),
            check: "cursor_approval",
            matches: true,
            empty: false,
        },
        Edge {
            name: "the placeholder's rest not dim",
            screen: edit(&fresh, |ls, at| {
                ls[at] = ls[at].replacen("P\x1b[0m\x1b[2m", "P\x1b[0m", 1)
            }),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "another letter under the cursor",
            screen: edit(&fresh, |ls, at| {
                ls[at] = ls[at].replacen("mP\x1b[0m", "mQ\x1b[0m", 1)
            }),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "a shell prompt after the footer",
            screen: format!("{}\n\x1b[0m$ ", fresh.trim_end()),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "a fourth footer line",
            screen: format!(
                "{}\n  \x1b[0m\x1b[2mone more\x1b[0m\n  \x1b[0m\x1b[2mand another\x1b[0m",
                fresh.trim_end()
            ),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "a third footer line (a wrapped folder line)",
            screen: format!(
                "{}\n  \x1b[0m\x1b[2m/scratch · main\x1b[0m",
                fresh.trim_end()
            ),
            check: "cursor_ansi",
            matches: true,
            empty: true,
        },
        Edge {
            name: "a look-alike draft with the cursor moved to its start (no dim code)",
            screen: edit(&fresh, |ls, at| ls[at] = ls[at].replace("\x1b[2m", "")),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "the placeholder with no cursor cell",
            screen: edit(&fresh, |ls, at| {
                ls[at] = ls[at].replace("\x1b[7m", "\x1b[2m")
            }),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "another placeholder",
            screen: edit(&fresh, |ls, at| {
                ls[at] = ls[at].replace("lan, search, build anything", "lan the next step         ")
            }),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "text after the placeholder's padding",
            screen: edit(&fresh, |ls, at| ls[at] = format!("{}x", ls[at])),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "no bottom rule",
            screen: edit(&fresh, |ls, at| {
                ls.remove(at + 1);
            }),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "no top rule",
            screen: edit(&fresh, |ls, at| {
                ls.remove(at - 1);
            }),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "a top rule not at the line start",
            screen: edit(&fresh, |ls, at| ls[at - 1] = format!("x{}", ls[at - 1])),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "a menu entry under the composer",
            screen: edit(&fresh, |ls, at| {
                ls.insert(at + 2, "   → \x1b[0m\x1b[1m/model [filter]\x1b[0m".into())
            }),
            check: "cursor_ansi",
            matches: false,
            empty: false,
        },
        Edge {
            name: "the screen without a final newline or padding",
            screen: fresh.trim_end().to_string(),
            check: "cursor_ansi",
            matches: true,
            empty: true,
        },
    ]
}

/// Each edge's failures against a compiled set.
fn edge_failures(compiled: &CompiledSet) -> Vec<String> {
    let mut out = Vec::new();
    for e in edges() {
        let ex = compiled.explain(&Read::new(ReadKind::VisibleAnsi, &e.screen).with_status("done"));
        let got = ex
            .empty
            .iter()
            .chain(ex.busy.iter())
            .find(|(n, _)| n == e.check)
            .map(|(_, m)| *m);
        if got != Some(e.matches) {
            out.push(format!("{}: {} matched {got:?}", e.name, e.check));
        }
        if ex.verdict.is_empty() != e.empty {
            out.push(format!("{}: verdict {:?}", e.name, ex.verdict));
        }
    }
    out
}

#[test]
fn hand_made_edges_hold() {
    let f = edge_failures(&CompiledSet::new(&set()).unwrap());
    assert!(f.is_empty(), "{f:#?}");
}

// ---------------------------------------------------------------------------------------------
// Fail closed.

#[test]
fn other_versions_and_harness_ids_are_unsupported() {
    let screen = fresh_idle();
    let r = Read::new(ReadKind::VisibleAnsi, &screen).with_status("idle");
    assert!(check_cursor(VERSION, &r).is_empty());
    assert!(check_builtin("cursor", &format!("  {VERSION}\n"), &r).is_empty());
    assert!(knows("cursor", VERSION));
    // the build hash is part of the version; the newer `agent` build and the date alone are not
    // the tested one
    for v in [
        "2026.09.02",
        "2026.09.15-d2fe57e",
        "2026.09.02-c22c1a4",
        "",
        "cursor",
    ] {
        assert!(!knows("cursor", v), "{v}");
        assert!(
            matches!(
                check_cursor(v, &r),
                Verdict::Unsupported(Unsupported::UntestedVersion { .. })
            ),
            "{v}"
        );
    }
    assert!(matches!(
        check_builtin("cursor-agent", VERSION, &r),
        Verdict::Unsupported(Unsupported::UnknownHarness(_))
    ));
}

#[test]
fn the_status_is_required_and_honoured() {
    let screen = fresh_idle();
    let r = Read::new(ReadKind::VisibleAnsi, &screen);
    assert_eq!(
        check_cursor(VERSION, &r),
        Verdict::Unsupported(Unsupported::StatusRequired)
    );
    assert_eq!(
        check_cursor(VERSION, &r.with_status("working")),
        Verdict::NotEmpty(Reason::Busy)
    );
    assert_eq!(
        check_cursor(VERSION, &r.with_status("blocked")),
        Verdict::NotEmpty(Reason::Dialog)
    );
    assert_eq!(
        check_cursor(VERSION, &r.with_status("unknown")),
        Verdict::NotEmpty(Reason::UnknownLayout)
    );
    assert!(check_cursor(VERSION, &r.with_status("done")).is_empty());
}

#[test]
fn only_the_ansi_read_is_offered_and_plain_text_is_refused_as_ansi() {
    for c in captures().iter().filter(|c| expected_empty(&c.state)) {
        let status = c.status.as_deref().unwrap();
        for (kind, text) in [
            (ReadKind::Visible, &c.visible),
            (ReadKind::Detection, &c.detection),
        ] {
            let v = check_cursor(VERSION, &Read::new(kind, text).with_status(status));
            assert!(
                matches!(v, Verdict::Unsupported(Unsupported::ReadKind { .. })),
                "line {}",
                c.line
            );
        }
        let plain = strip_sgr(&c.ansi).into_owned();
        let v = check_cursor(
            VERSION,
            &Read::new(ReadKind::VisibleAnsi, &plain).with_status(status),
        );
        assert_eq!(
            v,
            Verdict::Unsupported(Unsupported::NotAnsi),
            "line {}",
            c.line
        );
    }
}

#[test]
fn the_plain_reads_cannot_tell_a_look_alike_draft_from_the_placeholder() {
    // Why the set offers no plain read: the draft "Plan, search, build anything" reads exactly
    // like the empty composer once the attributes are gone.
    let cs = captures();
    let composer = |c: &Capture| {
        let ls = lines(&strip_sgr(&c.ansi));
        ls[composer_at(&ls)].trim_end().to_string()
    };
    let empty = cs.iter().find(|c| c.state == "idle-empty").unwrap();
    let look = cs
        .iter()
        .find(|c| c.state == "idle-unsent-lookalike")
        .unwrap();
    assert_eq!(composer(empty), composer(look));
    assert!(!check_cursor(VERSION, &read(look)).is_empty());
}

// ---------------------------------------------------------------------------------------------
// Mutations.

/// Replaces `from` with `to` in the regex of check `name` (which must contain it).
fn mutate(name: &str, from: &str, to: &str) -> PatternSet {
    let mut s = set();
    let mut hit = false;
    for r in &mut s.reads {
        let checks = r
            .empty
            .iter_mut()
            .chain(r.busy.iter_mut().map(|b| &mut b.check));
        for c in checks {
            if c.name == name {
                if let Matcher::Regex(src) = &mut c.matcher {
                    assert!(src.contains(from), "{name} has no {from:?}");
                    *src = src.replacen(from, to, 1);
                    hit = true;
                }
            }
        }
    }
    assert!(hit, "no check {name}");
    s
}

#[test]
fn every_mutation_is_caught() {
    let cases: &[(&str, &str, &str, &str)] = &[
        ("cursor_ansi", "drop the end anchor", r"\s*\z", ""),
        ("cursor_ansi", "any number of footer lines", "{1,2}", "{1,}"),
        (
            "cursor_ansi",
            "anything after the placeholder",
            r"[ \t]*\x1b\[0m)?[ \t]*\n",
            r"[^\n]*)?\n",
        ),
        (
            "cursor_ansi",
            "no dim code before the placeholder's rest",
            r"P\x1b\[0m\x1b\[2m",
            r"P\x1b\[0m(?:\x1b\[2m)?",
        ),
        (
            "cursor_ansi",
            "any letter under the cursor",
            "(?:P",
            "(?:[A-Z]",
        ),
        (
            "cursor_ansi",
            "drop the line start of the top rule",
            "(?m)^ ",
            "(?m) ",
        ),
        (
            "cursor_ansi",
            "only the fresh placeholder",
            "|A\\x1b",
            "|Z\\x1b",
        ),
        (
            "cursor_stop_hint",
            "misspell the hint",
            "to stop",
            "to halt",
        ),
        (
            "cursor_spinner",
            "spinner without blank cells",
            r"\x{2800}",
            r"\x{2801}",
        ),
        (
            "cursor_spinner",
            "only `Working`",
            r"[A-Za-z]+ing\b",
            r"Working\b",
        ),
        ("cursor_tasks", "misspell the count line", "tasks?", "jobs?"),
        (
            "cursor_approval",
            "drop the first alternative",
            r"run \(once\) \(y\)|",
            "",
        ),
    ];
    let mut report = Vec::new();
    for (check, what, from, to) in cases {
        let m = mutate(check, from, to);
        let compiled = CompiledSet::new(&m).unwrap_or_else(|e| panic!("{check} {what}: {e}"));
        let mut fp = 0;
        let mut fn_ = 0;
        for c in captures() {
            let v = compiled.check(&read(&c));
            match (expected_empty(&c.state), v.is_empty()) {
                (true, false) => fn_ += 1,
                (false, true) => fp += 1,
                _ => {}
            }
        }
        let proto = proto_differences(&compiled).len();
        let edges = edge_failures(&compiled).len();
        println!("{check:18} {what:45} FP {fp:2} FN {fn_:2} proto {proto:3} edges {edges}");
        if fp + fn_ + proto + edges == 0 {
            report.push(format!("{check}: {what}"));
        }
    }
    assert!(report.is_empty(), "mutations not caught: {report:#?}");
}

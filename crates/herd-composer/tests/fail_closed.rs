//! Every doubt gives a verdict other than Empty.

mod common;

use common::load;
use herd_composer::{
    check_builtin, check_claude, check_codex, check_pi, check_with, BoxPattern, Check, CompiledSet,
    Matcher, PatternSet, Read, ReadKind, ReadRules, Reason, Unsupported, Verdict, View,
};

/// The first capture with this state that has this read, as text.
fn screen(harness: &'static str, state: &str, kind: ReadKind) -> String {
    load(harness)
        .into_iter()
        .find(|c| c.state == state && c.reads.contains_key(&kind))
        .unwrap_or_else(|| panic!("{harness} {state} {kind:?}"))
        .reads[&kind]
        .clone()
}

/// The empty screens every test below starts from, each checked to be Empty first.
fn empties() -> Vec<(&'static str, &'static str, ReadKind, String)> {
    let v = vec![
        (
            "claude",
            "2.1.325",
            ReadKind::VisibleAnsi,
            screen("claude", "idle-empty", ReadKind::VisibleAnsi),
        ),
        (
            "claude",
            "2.1.325",
            ReadKind::Detection,
            screen("claude", "idle-empty", ReadKind::Detection),
        ),
        (
            "codex",
            "0.154.0",
            ReadKind::VisibleAnsi,
            screen("codex", "idle", ReadKind::VisibleAnsi),
        ),
        (
            "pi",
            "1.6.1",
            ReadKind::Detection,
            screen("pi", "idle_empty", ReadKind::Detection),
        ),
        (
            "pi",
            "1.6.1",
            ReadKind::VisibleAnsi,
            screen("pi", "idle_empty", ReadKind::VisibleAnsi),
        ),
    ];
    for (h, ver, k, t) in &v {
        assert!(
            check(h, ver, *k, t).is_empty(),
            "{h} {k:?} base screen must be Empty"
        );
    }
    v
}

fn check(harness: &str, version: &str, kind: ReadKind, text: &str) -> Verdict {
    // Codex needs herdr's status; give it a resting one so that only the screen decides.
    let read = if harness == "codex" {
        Read::new(kind, text).with_status("done")
    } else {
        Read::new(kind, text)
    };
    check_builtin(harness, version, &read)
}

#[test]
fn unknown_versions_are_unsupported() {
    for (h, ver, k, t) in empties() {
        for other in [
            "",
            "0",
            "2.1.326",
            "0.154.1",
            "1.6.0",
            "1.6.1-beta",
            "v1.6.1",
            "2.1.325 (Claude Code)",
        ] {
            if other == ver {
                continue;
            }
            let v = check(h, other, k, &t);
            assert!(
                matches!(v, Verdict::Unsupported(Unsupported::UntestedVersion { .. })),
                "{h} {other:?}: {v:?}"
            );
        }
        // surrounding whitespace from a `--version` line is ignored, nothing else
        assert!(check(h, &format!(" {ver}\n"), k, &t).is_empty());
    }
    // the per-dialect functions say the same
    let t = screen("claude", "idle-empty", ReadKind::VisibleAnsi);
    assert!(!check_claude("2.1.324", &Read::new(ReadKind::VisibleAnsi, &t)).is_empty());
    let t = screen("codex", "idle", ReadKind::VisibleAnsi);
    assert!(!check_codex(
        "0.172.0",
        &Read::new(ReadKind::VisibleAnsi, &t).with_status("done")
    )
    .is_empty());
    let t = screen("pi", "idle_empty", ReadKind::Detection);
    assert!(!check_pi("1.7.0", &Read::new(ReadKind::Detection, &t)).is_empty());
}

#[test]
fn unknown_harness_is_unsupported() {
    let t = screen("claude", "idle-empty", ReadKind::VisibleAnsi);
    let v = check_builtin("gemini", "2.1.325", &Read::new(ReadKind::VisibleAnsi, &t));
    assert_eq!(
        v,
        Verdict::Unsupported(Unsupported::UnknownHarness("gemini".into()))
    );
}

#[test]
fn empty_reads_are_not_empty() {
    for (h, ver, k, _) in empties() {
        for text in ["", " ", "\n", "\n\n\n", " \t \n  \r\n", "\u{a0}\n"] {
            let v = check(h, ver, k, text);
            assert_eq!(
                v,
                Verdict::NotEmpty(Reason::UnknownLayout),
                "{h} {k:?} {text:?}"
            );
        }
    }
}

#[test]
fn wrong_read_kinds_are_unsupported() {
    let ansi = screen("codex", "idle", ReadKind::VisibleAnsi);
    let plain = herd_composer::strip_sgr(&ansi).into_owned();
    for k in [ReadKind::Visible, ReadKind::Detection] {
        // even the plain form of a screen that is empty on the ANSI read
        let v = check_codex("0.154.0", &Read::new(k, &plain).with_status("done"));
        assert!(
            matches!(v, Verdict::Unsupported(Unsupported::ReadKind { .. })),
            "{v:?}"
        );
    }
    let det = screen("pi", "idle_empty", ReadKind::Detection);
    let v = check_pi("1.6.1", &Read::new(ReadKind::Visible, &det));
    assert!(
        matches!(v, Verdict::Unsupported(Unsupported::ReadKind { .. })),
        "{v:?}"
    );
    // Claude's plain visible read was never captured: not offered
    let a = screen("claude", "idle-empty", ReadKind::VisibleAnsi);
    let p = herd_composer::strip_sgr(&a).into_owned();
    let v = check_claude("2.1.325", &Read::new(ReadKind::Visible, &p));
    assert!(
        matches!(v, Verdict::Unsupported(Unsupported::ReadKind { .. })),
        "{v:?}"
    );
    // an ANSI read handed in as a plain read is not mistaken for one
    let v = check_claude("2.1.325", &Read::new(ReadKind::Detection, &a));
    assert!(!v.is_empty(), "ANSI text given as detection: {v:?}");
    // and the dangerous direction: a plain read handed in as the ANSI read. On plain text the
    // grey `❯` of a running turn is gone, so P_ANSI alone would accept a working screen.
    for state in ["working", "working-auto", "dead-after-exit", "idle-empty"] {
        for c in load("claude").iter().filter(|c| c.state == state) {
            let Some(a) = c.reads.get(&ReadKind::VisibleAnsi) else {
                continue;
            };
            let p = herd_composer::strip_sgr(a).into_owned();
            let v = check_claude("2.1.325", &Read::new(ReadKind::VisibleAnsi, &p));
            assert_eq!(
                v,
                Verdict::Unsupported(Unsupported::NotAnsi),
                "stripped {state} {} given as visible_ansi",
                c.origin
            );
            if let Some(d) = c.reads.get(&ReadKind::Detection) {
                // `--source detection --format ansi` carries no attributes either
                let v = check_claude("2.1.325", &Read::new(ReadKind::VisibleAnsi, d));
                assert_eq!(
                    v,
                    Verdict::Unsupported(Unsupported::NotAnsi),
                    "{}",
                    c.origin
                );
            }
        }
    }
    for (h, ver, kind) in [("codex", "0.154.0", "idle"), ("pi", "1.6.1", "idle_empty")] {
        let a = screen(h, kind, ReadKind::VisibleAnsi);
        let p = herd_composer::strip_sgr(&a).into_owned();
        let v = check_builtin(
            h,
            ver,
            &Read::new(ReadKind::VisibleAnsi, &p).with_status("done"),
        );
        assert_eq!(v, Verdict::Unsupported(Unsupported::NotAnsi), "{h}");
    }
}

#[test]
fn unrecognised_layouts_are_not_empty() {
    let shell = "λ host repo ∴ git:(main) ➜ \n";
    let noise = "hello\nworld\n────────────\n";
    for (h, ver, k, t) in empties() {
        for text in [shell, noise] {
            assert!(!check(h, ver, k, text).is_empty(), "{h} {k:?} {text:?}");
        }
        let lines: Vec<&str> = t.split('\n').collect();
        let without = |drop: &dyn Fn(&str) -> bool| -> String {
            lines
                .iter()
                .filter(|l| !drop(&herd_composer::strip_sgr(l)))
                .copied()
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut edits = vec![
            // only the top half of the screen
            ("half", lines[..lines.len() / 2].join("\n")),
            // twelve footer lines added after the composer
            (
                "long footer",
                format!("{t}\n{}", "  footer line\n".repeat(12)),
            ),
        ];
        if h == "codex" {
            // the footer line under the composer removed, or the composer line itself
            let last = lines.iter().rposition(|l| !l.trim().is_empty()).unwrap();
            edits.push(("no footer", lines[..last].join("\n")));
            edits.push((
                "no composer",
                without(&|l: &str| l.contains("Ask Codex to do anything")),
            ));
        } else {
            // every rule line removed: no composer box is left
            edits.push(("no rules", without(&|l: &str| l.contains("────────"))));
        }
        for (what, text) in edits {
            let v = check(h, ver, k, &text);
            assert!(!v.is_empty(), "{h} {k:?} {what}: {v:?}");
        }
    }
}

#[test]
fn stray_control_characters_are_not_empty() {
    for (h, ver, k, t) in empties() {
        for c in [
            '\r', '\0', '\x07', '\x08', '\x0b', '\x0c', '\x1c', '\x7f', '\u{85}', '\u{9b}',
        ] {
            // put it on the last line, where the patterns allow whitespace
            let text = format!("{t}{c}");
            assert_eq!(
                check(h, ver, k, &text),
                Verdict::NotEmpty(Reason::UnknownLayout),
                "{h} {k:?} {c:?}"
            );
        }
        // CRLF line ends are fine
        let crlf = t.replace("\r\n", "\n").replace('\n', "\r\n");
        assert!(check(h, ver, k, &crlf).is_empty(), "{h} {k:?} CRLF");
        let lf = t.replace("\r\n", "\n");
        assert!(check(h, ver, k, &lf).is_empty(), "{h} {k:?} LF");
    }
}

#[test]
fn codex_needs_a_resting_herdr_status() {
    let t = screen("codex", "idle", ReadKind::VisibleAnsi);
    let base = Read::new(ReadKind::VisibleAnsi, &t);
    assert_eq!(
        check_codex("0.154.0", &base),
        Verdict::Unsupported(Unsupported::StatusRequired)
    );
    assert!(check_codex("0.154.0", &base.with_status("idle")).is_empty());
    assert!(check_codex("0.154.0", &base.with_status("done")).is_empty());
    assert_eq!(
        check_codex("0.154.0", &base.with_status("working")),
        Verdict::NotEmpty(Reason::Busy)
    );
    assert_eq!(
        check_codex("0.154.0", &base.with_status("blocked")),
        Verdict::NotEmpty(Reason::Dialog)
    );
    for s in ["unknown", "", "Idle", "idle "] {
        assert_eq!(
            check_codex("0.154.0", &base.with_status(s)),
            Verdict::NotEmpty(Reason::UnknownLayout),
            "{s:?}"
        );
    }
}

fn one_regex_set(src: &str) -> PatternSet {
    PatternSet {
        harness: "x".into(),
        version: "1".into(),
        resting_status: vec![],
        reads: vec![ReadRules {
            read: ReadKind::Detection,
            empty: vec![Check {
                name: "e".into(),
                on: View::AsRead,
                matcher: Matcher::Regex(src.into()),
            }],
            busy: vec![],
            known_gap: None,
            reasons: vec![],
        }],
    }
}

#[test]
fn patterns_that_do_not_compile_are_unsupported() {
    let read = Read::new(ReadKind::Detection, "anything\n");
    // look-ahead, look-behind and \Z are not Rust regex syntax: exactly the prototypes' forms
    for bad in [
        r"(?!x)",
        r"(?<=a)b",
        r"a\Z",
        r"(",
        r"[z-a]",
        r"\p{NoSuchClass}",
    ] {
        let v = check_with(&one_regex_set(bad), "x", "1", &read);
        assert!(
            matches!(v, Verdict::Unsupported(Unsupported::BadPattern(_))),
            "{bad}: {v:?}"
        );
    }
    // a good pattern in the same frame does give a verdict
    assert!(check_with(&one_regex_set(r"any"), "x", "1", &read).is_empty());

    // each part of a box pattern, a busy check and a reason rule are compiled too
    let good_box = BoxPattern {
        top: "^-".into(),
        line: "^x$".into(),
        bottom: "^-".into(),
        footer_max: 8,
        footer_forbid: "^-".into(),
    };
    for part in 0..4 {
        let mut b = good_box.clone();
        match part {
            0 => b.top = "(?!x)".into(),
            1 => b.line = "(?!x)".into(),
            2 => b.bottom = "(?!x)".into(),
            _ => b.footer_forbid = "(?!x)".into(),
        }
        let mut set = one_regex_set("x");
        set.reads[0].empty[0].matcher = Matcher::Box(b);
        assert!(matches!(
            check_with(&set, "x", "1", &read),
            Verdict::Unsupported(Unsupported::BadPattern(_))
        ));
    }
    let mut set = one_regex_set("x");
    set.reads[0].busy.push(herd_composer::ReasonRule {
        reason: Reason::Busy,
        check: Check {
            name: "b".into(),
            on: View::NoSgr,
            matcher: Matcher::Regex("(?=y)".into()),
        },
    });
    assert!(matches!(
        check_with(&set, "x", "1", &read),
        Verdict::Unsupported(Unsupported::BadPattern(_))
    ));
    let mut set = one_regex_set("x");
    set.reads[0].reasons.push(herd_composer::ReasonRule {
        reason: Reason::Menu,
        check: Check {
            name: "r".into(),
            on: View::AsRead,
            matcher: Matcher::Regex("\\".into()),
        },
    });
    assert!(matches!(
        check_with(&set, "x", "1", &read),
        Verdict::Unsupported(Unsupported::BadPattern(_))
    ));
}

#[test]
fn malformed_sets_are_unsupported() {
    let read = Read::new(ReadKind::Detection, "anything\n");
    // no empty check: it would accept every screen
    let mut set = one_regex_set("x");
    set.reads[0].empty.clear();
    let v = check_with(&set, "x", "1", &read);
    assert!(
        matches!(v, Verdict::Unsupported(Unsupported::BadPattern(_))),
        "{v:?}"
    );
    assert!(CompiledSet::new(&set).is_err());
    // the same read kind twice
    let mut set = one_regex_set("x");
    set.reads.push(set.reads[0].clone());
    assert!(matches!(
        check_with(&set, "x", "1", &read),
        Verdict::Unsupported(Unsupported::BadPattern(_))
    ));
    // a set for another harness or version
    let set = one_regex_set("x");
    assert!(matches!(
        check_with(&set, "y", "1", &read),
        Verdict::Unsupported(Unsupported::UntestedVersion { .. })
    ));
    assert!(matches!(
        check_with(&set, "x", "2", &read),
        Verdict::Unsupported(Unsupported::UntestedVersion { .. })
    ));
}

#[test]
fn every_builtin_set_compiles_and_has_an_empty_check_per_read() {
    for set in herd_composer::builtin_sets() {
        let c = CompiledSet::new(&set).expect("compiles");
        assert!(!c.read_kinds().is_empty());
        for r in &set.reads {
            assert!(!r.empty.is_empty());
        }
        assert_eq!(
            herd_composer::builtin(&set.harness, &set.version),
            Some(set.clone())
        );
    }
    assert_eq!(herd_composer::builtin("claude", "2.1.324"), None);
}

#[cfg(feature = "serde")]
#[test]
fn a_manifest_can_carry_the_patterns() {
    // the shape a manifest's [composer] table takes, here as JSON
    let json = r#"{
        "harness": "pi", "version": "1.6.1",
        "reads": [{
            "read": "detection",
            "known_gap": "whitespace_only_draft",
            "empty": [{"name": "pi_detection",
                       "matcher": {"regex": "(?m)^─{10,}\\n[ \\t]*\\n─{10,}\\n(?:[^─\\n][^\\n]*\\n?){1,4}\\s*\\z"}}],
            "reasons": [{"reason": "dialog", "check": {"on": "no_sgr", "matcher": {"regex": "↑↓ navigate"}}}]
        }]
    }"#;
    let set: PatternSet = serde_json::from_str(json).expect("deserialises");
    let builtin = herd_composer::builtin("pi", "1.6.1").unwrap();
    assert_eq!(set.reads[0].empty, builtin.reads[0].empty);
    let t = screen("pi", "idle_empty", ReadKind::Detection);
    assert!(check_with(&set, "pi", "1.6.1", &Read::new(ReadKind::Detection, &t)).is_empty());
    // unknown keys are an error, as in the manifest schema
    let bad = json.replace("\"known_gap\"", "\"knwon_gap\"");
    assert!(serde_json::from_str::<PatternSet>(&bad).is_err());
}

//! Start dialogs: every capture that shows a trust dialog is recognised, on every
//! read kind the version offers, and no other capture of the three fixture files is.

mod common;

use common::{load, load_all, Capture};
use herd_composer::{knows, start_dialog, strip_sgr, Read, ReadKind, StartDialog};

/// The Codex captures whose screen shows the trust dialog, with the label the fixture gives
/// them. The verifier labelled its screens by what it expected to see: its `trust-dialog`
/// capture shows the update dialog that comes first, and the trust dialog it met after
/// skipping that one is labelled `dialog-hooks-review`.
const CODEX_TRUST_SCREENS: [(&str, &str, &str); 3] = [
    ("runner", "trust-detection.txt", "dialog-trust"),
    ("runner", "first-start-bare.txt", "dialog-first-start"),
    ("verifier", "after-skip", "dialog-hooks-review"),
];

fn shows_trust(c: &Capture) -> bool {
    match c.harness {
        "claude" => c.state == "trust",
        "codex" => CODEX_TRUST_SCREENS
            .iter()
            .any(|(source, origin, _)| c.source == *source && c.origin == *origin),
        _ => false,
    }
}

fn version(harness: &str) -> &'static str {
    match harness {
        "claude" => "2.1.325",
        "codex" => "0.154.0",
        "pi" => "1.6.1",
        _ => unreachable!(),
    }
}

/// The read kinds with start-dialog patterns.
fn offered(harness: &str, kind: ReadKind) -> bool {
    match harness {
        "claude" => matches!(kind, ReadKind::VisibleAnsi | ReadKind::Detection),
        "codex" => true,
        _ => false,
    }
}

fn check(c: &Capture, kind: ReadKind, text: &str) -> Option<StartDialog> {
    let read = Read {
        kind,
        text,
        herdr_status: c.herdr_status.as_deref(),
    };
    start_dialog(c.harness, version(c.harness), &read)
}

#[test]
fn every_trust_screen_is_recognised_and_no_other_capture_is() {
    let mut wrong = Vec::new();
    let mut found = std::collections::BTreeMap::<(&str, ReadKind), usize>::new();
    let mut none = 0;
    for c in load_all() {
        for (kind, text) in &c.reads {
            let want = (shows_trust(&c) && offered(c.harness, *kind)).then_some(StartDialog::Trust);
            let got = check(&c, *kind, text);
            if got != want {
                wrong.push(format!(
                    "{} line {} state {} origin {} read {}: got {got:?}, want {want:?}",
                    c.file,
                    c.line + 1,
                    c.state,
                    c.origin,
                    kind.as_str()
                ));
            }
            match got {
                Some(_) => *found.entry((c.harness, *kind)).or_default() += 1,
                None => none += 1,
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    // 32 Claude trust captures, each on the ANSI and the detection read
    assert_eq!(found.get(&("claude", ReadKind::VisibleAnsi)), Some(&32));
    assert_eq!(found.get(&("claude", ReadKind::Detection)), Some(&32));
    // Codex: trust-detection (detection), first-start-bare (visible), after-skip (both)
    assert_eq!(found.get(&("codex", ReadKind::Detection)), Some(&2));
    assert_eq!(found.get(&("codex", ReadKind::Visible)), Some(&2));
    assert_eq!(found.len(), 4, "{found:?}");
    assert!(none > 1000, "only {none} negative reads");
}

#[test]
fn every_claude_trust_capture_is_counted() {
    let trust: Vec<_> = load("claude")
        .into_iter()
        .filter(|c| c.state == "trust")
        .collect();
    assert_eq!(trust.len(), 32);
    for c in &trust {
        for kind in [ReadKind::VisibleAnsi, ReadKind::Detection] {
            let text = c.reads.get(&kind).expect("both reads captured");
            assert_eq!(
                check(c, kind, text),
                Some(StartDialog::Trust),
                "{}",
                c.origin
            );
        }
    }
}

/// The fixture labels the trust test relies on, so that a change to the fixtures is noticed.
#[test]
fn codex_fixture_labels_are_as_documented() {
    let codex = load("codex");
    for (source, origin, state) in CODEX_TRUST_SCREENS {
        let c = codex
            .iter()
            .find(|c| c.source == source && c.origin == origin)
            .unwrap_or_else(|| panic!("capture {source} {origin}"));
        assert_eq!(c.state, state);
        assert!(c
            .reads
            .values()
            .all(|t| t.contains("Do you trust the contents of this directory?")));
    }
    let labelled: Vec<_> = codex.iter().filter(|c| c.state == "dialog-trust").collect();
    assert_eq!(labelled.len(), 2);
    let update = labelled
        .iter()
        .find(|c| c.origin == "trust-dialog")
        .expect("the verifier's dialog-trust capture");
    assert!(!update.reads.is_empty());
    for (kind, text) in &update.reads {
        assert!(text.contains("Update available!"), "{}", kind.as_str());
        assert!(!text.contains("trust the contents"), "{}", kind.as_str());
        assert_eq!(check(update, *kind, text), None);
    }
}

/// No Codex ANSI read of the trust dialog was captured. The patterns run on the SGR-stripped
/// text, and on every Codex capture with both reads that text is the plain visible read, line
/// for line (trailing blanks aside), so the visible read stands in for it.
#[test]
fn codex_stripped_ansi_reads_equal_the_visible_reads() {
    let lines = |t: &str| -> Vec<String> {
        t.replace("\r\n", "\n")
            .trim_end()
            .lines()
            .map(|l| l.trim_end().to_string())
            .collect()
    };
    let mut both = 0;
    for c in load("codex") {
        if let (Some(a), Some(p)) = (
            c.reads.get(&ReadKind::VisibleAnsi),
            c.reads.get(&ReadKind::Visible),
        ) {
            both += 1;
            assert_eq!(lines(&strip_sgr(a)), lines(p), "{}", c.origin);
        }
    }
    assert!(both >= 100, "{both}");
}

#[test]
fn codex_trust_screens_with_sgr_codes_are_recognised_on_the_ansi_read() {
    for c in load("codex").iter().filter(|c| shows_trust(c)) {
        for text in c.reads.values() {
            let ansi: String = text
                .lines()
                .map(|l| format!("\x1b[0m{l}\x1b[0m\n"))
                .collect();
            assert_eq!(
                check(c, ReadKind::VisibleAnsi, &ansi),
                Some(StartDialog::Trust),
                "{}",
                c.origin
            );
        }
    }
}

fn claude_trust() -> (String, String) {
    let c = load("claude")
        .into_iter()
        .find(|c| c.state == "trust")
        .unwrap();
    (
        c.reads[&ReadKind::VisibleAnsi].clone(),
        c.reads[&ReadKind::Detection].clone(),
    )
}

fn codex_trust() -> String {
    load("codex")
        .into_iter()
        .find(|c| c.origin == "first-start-bare.txt")
        .unwrap()
        .reads[&ReadKind::Visible]
        .clone()
}

#[test]
fn fail_closed() {
    let (ansi, det) = claude_trust();
    let a = Read::new(ReadKind::VisibleAnsi, &ansi);
    let d = Read::new(ReadKind::Detection, &det);
    assert_eq!(
        start_dialog("claude", "2.1.325", &a),
        Some(StartDialog::Trust)
    );
    assert_eq!(
        start_dialog("claude", " 2.1.325\n", &d),
        Some(StartDialog::Trust)
    );
    // untested versions, unknown or other harnesses
    for (h, v) in [
        ("claude", "2.1.326"),
        ("claude", "2.1.32"),
        ("claude", "2.1.325 (Claude Code)"),
        ("claude", ""),
        ("claude-code", "2.1.325"),
        ("Claude", "2.1.325"),
        ("codex", "2.1.325"),
        ("pi", "1.6.1"),
        ("", ""),
    ] {
        assert_eq!(start_dialog(h, v, &a), None, "{h} {v}");
        assert_eq!(start_dialog(h, v, &d), None, "{h} {v}");
    }
    // Claude's plain visible read has no tested pattern
    let plain = strip_sgr(&ansi).into_owned();
    assert_eq!(
        start_dialog("claude", "2.1.325", &Read::new(ReadKind::Visible, &plain)),
        None
    );
    // empty and blank reads
    for t in ["", "\n", "   \n\n"] {
        for k in [
            ReadKind::VisibleAnsi,
            ReadKind::Visible,
            ReadKind::Detection,
        ] {
            assert_eq!(start_dialog("claude", "2.1.325", &Read::new(k, t)), None);
            assert_eq!(start_dialog("codex", "0.154.0", &Read::new(k, t)), None);
        }
    }
    // each harness's dialog is not the other's
    let cx = codex_trust();
    assert_eq!(
        start_dialog("claude", "2.1.325", &Read::new(ReadKind::Detection, &cx)),
        None
    );
    assert_eq!(
        start_dialog("codex", "0.154.0", &Read::new(ReadKind::Detection, &det)),
        None
    );
    assert_eq!(
        start_dialog("codex", "0.154.0", &Read::new(ReadKind::Detection, &cx)),
        Some(StartDialog::Trust)
    );
    // the status is not looked at
    assert_eq!(
        start_dialog("claude", "2.1.325", &d.with_status("idle")),
        Some(StartDialog::Trust)
    );
}

#[test]
fn the_dialog_must_be_the_last_thing_on_screen() {
    let (_, det) = claude_trust();
    let cx = codex_trust();
    // the same words quoted in a transcript above an empty composer
    let composer =
        "\n────────────────────────\n❯\u{a0}\n────────────────────────\n  ? for shortcuts\n";
    for (h, v, t) in [("claude", "2.1.325", &det), ("codex", "0.154.0", &cx)] {
        let read = |s: &str| start_dialog(h, v, &Read::new(ReadKind::Detection, s));
        assert_eq!(read(t), Some(StartDialog::Trust), "{h}");
        assert_eq!(read(&format!("{t}{composer}")), None, "{h}");
        assert_eq!(read(&format!("{}\nmore\n", t.trim_end())), None, "{h}");
        // CRLF line ends and trailing blank lines are allowed
        assert_eq!(
            read(&t.replace('\n', "\r\n")),
            Some(StartDialog::Trust),
            "{h}"
        );
        assert_eq!(
            read(&format!("{t}\n\n   \n")),
            Some(StartDialog::Trust),
            "{h}"
        );
        // without the key hint, or without one of the choices, it is not the dialog
        let cut: String = t
            .lines()
            .filter(|l| !l.contains("Enter to confirm") && !l.contains("Press enter"))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(read(&cut), None, "{h}");
        let cut: String = t
            .lines()
            .filter(|l| !l.contains("No, exit") && !l.contains("No, quit"))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(read(&cut), None, "{h}");
    }
    // Codex: the question is required
    let cut: String = cx
        .lines()
        .filter(|l| !l.contains("Do you trust"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_eq!(
        start_dialog("codex", "0.154.0", &Read::new(ReadKind::Visible, &cut)),
        None
    );
}

#[test]
fn both_selections_are_recognised() {
    let (_, det) = claude_trust();
    let yes = det
        .replace(" ❯ No, exit", "   No, exit")
        .replace("   Yes, I trust this folder", " ❯ Yes, I trust this folder");
    assert_ne!(yes, det);
    assert_eq!(
        start_dialog("claude", "2.1.325", &Read::new(ReadKind::Detection, &yes)),
        Some(StartDialog::Trust)
    );
    let cx = codex_trust();
    let no = cx
        .replace("› 1. Yes, continue", "  1. Yes, continue")
        .replace("  2. No, quit", "› 2. No, quit");
    assert_ne!(no, cx);
    assert_eq!(
        start_dialog("codex", "0.154.0", &Read::new(ReadKind::Visible, &no)),
        Some(StartDialog::Trust)
    );
}

#[test]
fn knows_is_true_only_for_a_built_in_composer_set() {
    for s in herd_composer::builtin_sets() {
        assert!(knows(&s.harness, &s.version));
        assert!(knows(&s.harness, &format!(" {}\n", s.version)));
    }
    assert!(knows("claude", "2.1.325"));
    assert!(knows("codex", "0.154.0"));
    assert!(knows("pi", "1.6.1"));
    for (h, v) in [
        ("claude", "2.1.326"),
        ("claude", "2.1.325 (Claude Code)"),
        ("codex", "0.172.0"),
        ("pi", "1.6.2"),
        ("pi", ""),
        ("claude-code", "2.1.325"),
        ("", ""),
    ] {
        assert!(!knows(h, v), "{h} {v}");
    }
}

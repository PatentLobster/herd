//! Codex 0.154.0 with the composer background of 28 Nov: the empty composer line carries
//! `\x1b[48;2;67;71;81m` after the codes of each run and padding after the placeholder. The
//! live run kept that line only, so
//! `tests/fixtures/codex-0.154.0-bg.jsonl` holds 27 Nov captures with the composer line rebuilt
//! in that form (`tests/python/codex_bg.py`), each with the verdict it must get. The built-in
//! set must find every empty one empty and no other one; the 27 Nov patterns missed every
//! empty one, which is the fault the live run saw (`composer_not_empty`).

use std::fs;
use std::path::PathBuf;

use herd_composer::{check_codex, CompiledSet, Matcher, Read, ReadKind, Reason, Verdict};
use serde_json::Value;

/// The captured composer line, byte for byte.
const CAPTURED: &str = "\x1b[1m\x1b[48;2;67;71;81m›\x1b[0m\x1b[48;2;67;71;81m \x1b[0m\x1b[2m\x1b[48;2;67;71;81mAsk Codex to do anything\x1b[0m";

/// The two empty patterns as they were before 28 Nov.
const OLD_ANSI: &str = r"\x1b\[1m›\x1b\[0m \x1b\[0m\x1b\[2mAsk Codex to do anything\x1b\[0m[^\n]*\r?\n[^\n]*\r?\n[^\n]*\S[^\n]*\s*\z";
const OLD_PLAIN: &str = r"(?m)^› Ask Codex to do anything\n[ \t]*\n  \S[^\n]*\s*\z";

struct Screen {
    state: String,
    variant: String,
    expect: String,
    status: String,
    text: String,
}

fn screens() -> Vec<Screen> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex-0.154.0-bg.jsonl");
    fs::read_to_string(path)
        .expect("codex-0.154.0-bg.jsonl")
        .lines()
        .map(|l| {
            let v: Value = serde_json::from_str(l).expect("fixture line is JSON");
            let s = |k: &str| v[k].as_str().unwrap_or_else(|| panic!("{k}")).to_string();
            assert_eq!(s("source"), "rebuilt");
            Screen {
                state: s("state"),
                variant: s("variant"),
                expect: s("expect"),
                status: s("herdr_status"),
                text: s("visible_ansi"),
            }
        })
        .collect()
}

fn reason(name: &str) -> Reason {
    match name {
        "UnsentText" => Reason::UnsentText,
        "Menu" => Reason::Menu,
        "Busy" => Reason::Busy,
        "Dialog" => Reason::Dialog,
        other => panic!("no reason {other}"),
    }
}

fn verdict(text: &str, status: &str) -> Verdict {
    check_codex(
        "0.154.0",
        &Read::new(ReadKind::VisibleAnsi, text).with_status(status),
    )
}

#[test]
fn every_rebuilt_screen_gets_its_verdict() {
    let all = screens();
    let (mut empty, mut not) = (0, 0);
    for s in &all {
        let got = verdict(&s.text, &s.status);
        let what = format!("{} ({}): {got:?}", s.state, s.variant);
        if s.expect == "empty" {
            assert_eq!(got, Verdict::Empty { known_gap: None }, "{what}");
            empty += 1;
        } else {
            assert_eq!(got, Verdict::NotEmpty(reason(&s.expect)), "{what}");
            not += 1;
        }
    }
    println!(
        "{} rebuilt screens: {empty} empty, {not} not empty",
        all.len()
    );
    assert_eq!((empty, not), (6, 10));
}

#[test]
fn the_empty_screens_hold_the_captured_line() {
    for s in screens().iter().filter(|s| s.expect == "empty") {
        assert!(s.text.contains(CAPTURED), "{} ({})", s.state, s.variant);
    }
}

/// The fault itself: the 27 Nov patterns refuse every empty screen with the background, and
/// nothing else changed between the two sets but the background, the padding and the busy
/// check's room for both.
#[test]
fn the_patterns_of_27_nov_miss_every_empty_rebuilt_screen() {
    let mut old = herd_composer::builtin_sets()
        .into_iter()
        .find(|s| s.harness == "codex")
        .unwrap();
    for c in &mut old.reads[0].empty {
        c.matcher = Matcher::Regex(
            match c.name.as_str() {
                "codex_ansi" => OLD_ANSI,
                "codex_plain" => OLD_PLAIN,
                other => panic!("{other}"),
            }
            .to_string(),
        );
    }
    let old = CompiledSet::new(&old).unwrap();
    for s in screens().iter().filter(|s| s.expect == "empty") {
        let got = old.check(&Read::new(ReadKind::VisibleAnsi, &s.text).with_status(&s.status));
        assert_eq!(
            got,
            Verdict::NotEmpty(Reason::UnsentText),
            "{} ({})",
            s.state,
            s.variant
        );
    }
}

/// Fail closed with the background too: an empty screen is empty only at a resting status,
/// and text after the placeholder, a missing dim code or a missing bold `›` is not empty.
#[test]
fn the_background_does_not_open_anything_else() {
    let idle = screens()
        .into_iter()
        .find(|s| s.state == "idle" && s.variant == "bg")
        .unwrap();
    assert!(verdict(&idle.text, "idle").is_empty());
    assert!(verdict(&idle.text, "done").is_empty());
    for status in ["working", "blocked", "unknown"] {
        assert!(!verdict(&idle.text, status).is_empty(), "{status}");
    }
    let edits: [(&str, String); 4] = [
        (
            "text after the placeholder",
            CAPTURED.replace("anything\x1b[0m", "anything\x1b[0m\x1b[48;2;67;71;81m x"),
        ),
        ("no dim code", CAPTURED.replace("\x1b[2m", "")),
        ("no bold code", CAPTURED.replace("\x1b[1m", "")),
        (
            "another code than a background",
            CAPTURED.replace("48;2;67;71;81m›", "38;2;67;71;81m›"),
        ),
    ];
    for (what, line) in edits {
        let text = idle.text.replace(CAPTURED, &line);
        assert_ne!(text, idle.text, "{what}");
        assert!(!verdict(&text, "idle").is_empty(), "{what}");
    }
}

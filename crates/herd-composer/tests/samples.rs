//! The embedded sample screens (feature `samples`).
#![cfg(feature = "samples")]

use std::fs;
use std::path::PathBuf;

use herd_composer::samples::{labels, screen, screens, status};
use herd_composer::{check_builtin, start_dialog, Read, ReadKind, StartDialog, Verdict};
use serde_json::Value;

const SETS: [(&str, &str); 5] = [
    ("claude", "2.1.325"),
    ("claude", "2.1.330"),
    ("claude", "2.1.351"),
    ("codex", "0.154.0"),
    ("pi", "1.6.1"),
];
const KINDS: [ReadKind; 3] = [
    ReadKind::VisibleAnsi,
    ReadKind::Visible,
    ReadKind::Detection,
];

const REQUIRED: [(&str, &[&str]); 3] = [
    (
        "claude",
        &[
            "idle-empty",
            "working",
            "trust",
            "blocked",
            "idle-unsent",
            "plan-dialog",
        ],
    ),
    (
        "codex",
        &[
            "idle-small",
            "working-small",
            "dialog-trust",
            "unsent-small",
        ],
    ),
    ("pi", &["idle_empty", "working_thinking", "gate_dialog"]),
];

const IDLE: [&str; 3] = ["idle-empty", "idle-small", "idle_empty"];

/// The read kinds the built-in composer set of the harness checks.
fn checked(harness: &str, kind: ReadKind) -> bool {
    match harness {
        "codex" => kind == ReadKind::VisibleAnsi,
        _ => kind != ReadKind::Visible,
    }
}

fn read_with_status<'a>(harness: &str, kind: ReadKind, text: &'a str) -> Read<'a> {
    let read = Read::new(kind, text);
    // Codex's set requires herdr's status; give it a resting one, so that only the screen decides
    if harness == "codex" {
        read.with_status("idle")
    } else {
        read
    }
}

#[test]
fn the_required_labels_have_samples() {
    for (harness, version) in SETS {
        let want = REQUIRED.iter().find(|(h, _)| *h == harness).unwrap().1;
        let have = labels(harness, version);
        for label in want {
            assert!(
                have.contains(label),
                "{harness} {version} {label}: {have:?}"
            );
            let n: usize = KINDS
                .iter()
                .map(|k| screens(harness, version, label, *k).len())
                .max()
                .unwrap();
            assert!((1..=3).contains(&n), "{harness} {version} {label}: {n}");
        }
    }
    // 2.1.330 and 2.1.351 have the same labels as 2.1.325
    assert_eq!(labels("claude", "2.1.330"), labels("claude", "2.1.325"));
    assert_eq!(labels("claude", "2.1.351"), labels("claude", "2.1.325"));
    assert!(labels("claude", "2.1.326").is_empty());
    assert!(labels("nobody", "1").is_empty());
    assert_eq!(labels("claude", " 2.1.325 "), labels("claude", "2.1.325"));
}

#[test]
fn screen_returns_the_field_of_the_read_kind() {
    let a = screen("claude", "2.1.325", "idle-empty", ReadKind::VisibleAnsi).unwrap();
    let d = screen("claude", "2.1.325", "idle-empty", ReadKind::Detection).unwrap();
    assert!(a.contains('\x1b'));
    assert!(!d.contains('\x1b'));
    assert_eq!(
        screen("claude", "2.1.325", "idle-empty", ReadKind::Visible),
        None
    );
    // Claude 2.1.330's captures have the plain visible read and herdr's status too
    let v = screen("claude", "2.1.330", "idle-empty", ReadKind::Visible).unwrap();
    assert!(!v.contains('\x1b'));
    assert_eq!(
        status("claude", "2.1.330", "idle-empty", ReadKind::VisibleAnsi),
        Some("idle")
    );
    assert_eq!(
        status("claude", "2.1.330", "trust", ReadKind::Detection),
        Some("blocked")
    );
    // and so do 2.1.351's; herdr says `blocked` at its plan dialog (2.1.330: `idle`)
    let v = screen("claude", "2.1.351", "idle-empty", ReadKind::Visible).unwrap();
    assert!(!v.contains('\x1b'));
    assert_eq!(
        status("claude", "2.1.351", "plan-dialog", ReadKind::VisibleAnsi),
        Some("blocked")
    );
    assert_eq!(
        status("claude", "2.1.330", "plan-dialog", ReadKind::VisibleAnsi),
        Some("idle")
    );
    // Codex idle-small: one capture has the ANSI read, the others the plain ones
    assert!(screen("codex", "0.154.0", "idle-small", ReadKind::VisibleAnsi).is_some());
    assert!(screen("codex", "0.154.0", "idle-small", ReadKind::Detection).is_some());
    assert_eq!(
        screen("codex", "0.154.0", "working-small", ReadKind::VisibleAnsi),
        None
    );
    assert_eq!(
        status("codex", "0.154.0", "idle-small", ReadKind::VisibleAnsi),
        Some("done")
    );
    assert_eq!(
        status("claude", "2.1.325", "idle-empty", ReadKind::VisibleAnsi),
        None
    );
    assert_eq!(
        screen("claude", "2.1.325", "no-such-label", ReadKind::VisibleAnsi),
        None
    );
    assert_eq!(
        screen("claude", "2.1.326", "idle-empty", ReadKind::VisibleAnsi),
        None
    );
    assert_eq!(
        screen("pi", "2.1.325", "idle-empty", ReadKind::VisibleAnsi),
        None
    );
    assert_eq!(
        screen("claude", " 2.1.325", "trust", ReadKind::Detection),
        screen("claude", "2.1.325", "trust", ReadKind::Detection)
    );
}

#[test]
fn idle_samples_are_empty_and_no_other_sample_is() {
    let mut empty_reads = 0;
    for (harness, version) in SETS {
        for label in labels(harness, version) {
            let idle = IDLE.contains(&label);
            let mut checked_reads = 0;
            for kind in KINDS {
                for text in screens(harness, version, label, kind) {
                    let verdict =
                        check_builtin(harness, version, &read_with_status(harness, kind, text));
                    if idle && checked(harness, kind) {
                        assert!(
                            matches!(verdict, Verdict::Empty { .. }),
                            "{harness} {label} {}: {verdict:?}",
                            kind.as_str()
                        );
                        empty_reads += 1;
                        checked_reads += 1;
                    } else {
                        assert!(
                            !verdict.is_empty(),
                            "{harness} {label} {}: {verdict:?}",
                            kind.as_str()
                        );
                    }
                }
            }
            if idle {
                assert!(checked_reads > 0, "{harness} {label} has no checkable read");
            }
        }
    }
    // Claude 2.1.325 3 x 2, Claude 2.1.330 and 2.1.351 2 x 2 each, Codex 1 (ANSI), Pi 3 x 2
    assert_eq!(empty_reads, 21);
}

#[test]
fn trust_samples_are_start_dialogs_and_no_other_sample_is() {
    for (harness, version) in SETS {
        for label in labels(harness, version) {
            let trust = label == "trust" || label == "dialog-trust";
            for kind in KINDS {
                for text in screens(harness, version, label, kind) {
                    let got = start_dialog(harness, version, &Read::new(kind, text));
                    let offered =
                        harness == "codex" || (harness == "claude" && kind != ReadKind::Visible);
                    let want = (trust && offered).then_some(StartDialog::Trust);
                    assert_eq!(got, want, "{harness} {label} {}", kind.as_str());
                }
            }
        }
    }
}

fn dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(name)
}

/// Every sample line is a fixture line. The Codex `dialog-trust` lines differ only in `state`
/// (the fixture's label moved to `fixture_state`).
#[test]
fn every_sample_line_is_copied_from_the_fixtures() {
    for (harness, version) in SETS {
        let file = format!("{harness}-{version}.jsonl");
        let fixtures: Vec<Value> = fs::read_to_string(dir("tests/fixtures").join(&file))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let samples = fs::read_to_string(dir("samples").join(&file)).unwrap();
        let mut n = 0;
        for line in samples.lines() {
            let mut v: Value = serde_json::from_str(line).unwrap();
            if let Some(orig) = v.as_object_mut().unwrap().remove("fixture_state") {
                assert_eq!(v["state"], "dialog-trust", "{file}: {line:.80}");
                v["state"] = orig;
            }
            assert!(
                fixtures.contains(&v),
                "{file}: not a fixture line: {line:.120}"
            );
            n += 1;
        }
        assert!(n >= 9, "{file}: {n}");
    }
}

#[test]
fn samples_hold_only_placeholders() {
    for (harness, version) in SETS {
        let file = format!("{harness}-{version}.jsonl");
        let text = fs::read_to_string(dir("samples").join(&file)).unwrap();
        // no home folders, and no environment dump (a prompt may name a variable)
        for bad in ["/Users/", "/home/", "HERDR_SOCKET_PATH", "HERDR_PANE_ID="] {
            assert!(!text.contains(bad), "{file} holds {bad}");
        }
    }
}

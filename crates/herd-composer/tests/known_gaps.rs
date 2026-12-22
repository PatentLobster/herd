//! The one known acceptance, text of only spaces, as a named and tested exception.

mod common;

use common::{load, read_of, Capture};
use herd_composer::{check_builtin, KnownGap, ReadKind, Reason, Verdict};

const GAP: Verdict = Verdict::Empty {
    known_gap: Some(KnownGap::WhitespaceOnlyDraft),
};

fn verdict(c: &Capture, kind: ReadKind) -> Verdict {
    let version = match c.harness {
        "claude" => "2.1.325",
        "codex" => "0.154.0",
        _ => "1.6.1",
    };
    check_builtin(c.harness, version, &read_of(c, kind, &c.reads[&kind]))
}

fn with_state(harness: &'static str, states: &[&str]) -> Vec<Capture> {
    let v: Vec<Capture> = load(harness)
        .into_iter()
        .filter(|c| states.contains(&c.state.as_str()))
        .collect();
    assert!(!v.is_empty(), "{harness} {states:?}");
    v
}

/// The composer line of a screen: the last line with `❯`.
fn claude_composer_line(ansi: &str) -> String {
    ansi.replace("\r\n", "\n")
        .split('\n')
        .rfind(|l| l.contains('❯'))
        .unwrap()
        .to_string()
}

#[test]
fn claude_spaces_are_accepted_with_the_gap_named_on_every_read() {
    let caps = with_state("claude", &["idle-unsent-spaces"]);
    for c in &caps {
        for kind in [ReadKind::VisibleAnsi, ReadKind::Detection] {
            assert_eq!(verdict(c, kind), GAP, "{} {kind:?}", c.origin);
        }
    }
}

#[test]
fn claude_ansi_read_cannot_close_the_gap() {
    // herdr's read drops trailing spaces: the composer line with three typed spaces is byte for
    // byte the one of an empty composer, so no pattern on this read can tell them apart
    let spaces = &with_state("claude", &["idle-unsent-spaces"])[0].reads[&ReadKind::VisibleAnsi];
    let empty = &with_state("claude", &["idle-empty"])
        .into_iter()
        .find(|c| c.source == "verifier")
        .unwrap()
        .reads[&ReadKind::VisibleAnsi];
    assert_eq!(claude_composer_line(spaces), claude_composer_line(empty));
    assert_eq!(claude_composer_line(spaces), "❯\u{a0}");
}

#[test]
fn pi_detection_accepts_spaces_with_the_gap_named() {
    for c in with_state(
        "pi",
        &[
            "idle_unsent_one_space",
            "one_space",
            "four_spaces",
            "one_space_cursor_left",
        ],
    ) {
        assert_eq!(
            verdict(&c, ReadKind::Detection),
            GAP,
            "{} {}",
            c.state,
            c.origin
        );
    }
}

#[test]
fn pi_ansi_closes_the_gap_while_the_cursor_is_after_the_spaces() {
    for c in with_state("pi", &["idle_unsent_one_space", "one_space", "four_spaces"]) {
        assert_eq!(
            verdict(&c, ReadKind::VisibleAnsi),
            Verdict::NotEmpty(Reason::UnsentText),
            "{} {}",
            c.state,
            c.origin
        );
    }
}

#[test]
fn pi_ansi_keeps_the_gap_when_the_cursor_was_moved_to_column_0() {
    // one space, then Left: the composer line is `ESC[0m ESC[7m␠ESC[0m` plus spaces, exactly the
    // empty line
    for c in with_state("pi", &["one_space_cursor_left"]) {
        assert_eq!(verdict(&c, ReadKind::VisibleAnsi), GAP, "{}", c.origin);
    }
}

#[test]
fn codex_has_no_gap_a_spaces_draft_removes_the_placeholder() {
    for c in with_state("codex", &["unsent-spaces"]) {
        assert_eq!(
            verdict(&c, ReadKind::VisibleAnsi),
            Verdict::NotEmpty(Reason::UnsentText),
            "{}",
            c.origin
        );
    }
    for set in herd_composer::builtin_sets()
        .iter()
        .filter(|s| s.harness == "codex")
    {
        assert!(set.reads.iter().all(|r| r.known_gap.is_none()));
    }
}

#[test]
fn the_gap_is_reported_only_for_whitespace_drafts() {
    // An Empty verdict carries the gap on these reads whatever the screen; what matters is that
    // no capture labelled anything but empty or spaces is Empty at all (the fixture test), and
    // that the reads which can tell spaces apart carry no gap where they need none.
    for set in herd_composer::builtin_sets() {
        for r in &set.reads {
            let expected = match (set.harness.as_str(), r.read) {
                // Cursor: spaces draw the arrow without the dim code and the cursor after them,
                // so they are `UnsentText` (tests/cursor.rs)
                ("codex", _) | ("cursor", _) => None,
                _ => Some(KnownGap::WhitespaceOnlyDraft),
            };
            assert_eq!(r.known_gap, expected, "{} {:?}", set.harness, r.read);
        }
    }
}

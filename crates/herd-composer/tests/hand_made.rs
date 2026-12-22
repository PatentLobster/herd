//! Hand-made screens and edited captures for what no capture shows: a dialog drawn below an
//! empty composer, a working `❯` in the default colour, plain text handed in as the ANSI read,
//! a non-resting herdr status passed for Claude or Pi, and the check-level edges that pin parts
//! of the patterns (`common::hand::edges`, also used by `tests/mutation.rs`).

mod common;

use common::hand::{self, claude_ansi, pi_ansi, pi_detection, plain, CLAUDE_FOOTER, PI_FOOTER};
use common::load;
use herd_composer::{
    check_builtin, strip_sgr, CompiledSet, KnownGap, Read, ReadKind, Reason, Unsupported, Verdict,
};

fn version(harness: &str) -> &'static str {
    match harness {
        "claude" => "2.1.325",
        "codex" => "0.154.0",
        _ => "1.6.1",
    }
}

fn check(harness: &str, kind: ReadKind, text: &str) -> Verdict {
    let read = if harness == "codex" {
        Read::new(kind, text).with_status("done")
    } else {
        Read::new(kind, text)
    };
    check_builtin(harness, version(harness), &read)
}

#[test]
fn every_edge_holds_with_the_builtin_sets() {
    let edges = hand::edges();
    for e in &edges {
        let set = CompiledSet::new(&common::builtin_set(e.harness)).unwrap();
        let read = if e.harness == "codex" {
            Read::new(e.read, &e.text).with_status("done")
        } else {
            Read::new(e.read, &e.text)
        };
        let ex = set.explain(&read);
        let got = ex
            .empty
            .iter()
            .chain(ex.busy.iter())
            .find(|(n, _)| n == e.check)
            .map(|(_, m)| *m);
        assert_eq!(
            got,
            Some(e.matches),
            "{} {:?} {} on {}: {:?}",
            e.harness,
            e.read,
            e.check,
            e.what,
            e.text
        );
    }
    println!("{} edges hold", edges.len());
}

#[test]
fn hand_made_base_screens_are_empty() {
    let nb = "❯\u{a0}";
    let a = claude_ansi(&[], nb, &[CLAUDE_FOOTER]);
    assert!(check("claude", ReadKind::VisibleAnsi, &a).is_empty());
    assert!(check("claude", ReadKind::Detection, &plain(&a)).is_empty());
    assert!(check("pi", ReadKind::Detection, &pi_detection(&[], &PI_FOOTER)).is_empty());
    assert!(check("pi", ReadKind::VisibleAnsi, &pi_ansi(&[], &PI_FOOTER)).is_empty());
    assert!(check("codex", ReadKind::VisibleAnsi, &hand::codex_idle()).is_empty());
}

// ---- finding: a wrong read kind for Claude in the dangerous direction

#[test]
fn every_real_ansi_read_has_an_sgr_sequence() {
    // so refusing an ANSI read without one costs no capture
    let mut n = 0;
    for c in common::load_all() {
        if let Some(a) = c.reads.get(&ReadKind::VisibleAnsi) {
            assert_ne!(strip_sgr(a), a.as_str(), "{} {}", c.harness, c.origin);
            n += 1;
        }
    }
    assert_eq!(n, 266 + 168 + 238);
}

#[test]
fn plain_text_given_as_the_ansi_read_is_refused() {
    let mut n = 0;
    for c in common::load_all() {
        // the SGR-stripped ANSI read (a forgotten `--format ansi`) ...
        let mut plains: Vec<String> = Vec::new();
        if let Some(a) = c.reads.get(&ReadKind::VisibleAnsi) {
            plains.push(strip_sgr(&a.replace("\r\n", "\n")).into_owned());
        }
        // ... and the detection read (`--source detection --format ansi` has no attributes)
        if let Some(d) = c.reads.get(&ReadKind::Detection) {
            plains.push(d.clone());
        }
        for p in &plains {
            let mut read = Read::new(ReadKind::VisibleAnsi, p);
            if c.harness == "codex" {
                read = read.with_status("done");
            }
            let v = check_builtin(c.harness, version(c.harness), &read);
            assert_eq!(
                v,
                Verdict::Unsupported(Unsupported::NotAnsi),
                "{} {} {}",
                c.harness,
                c.state,
                c.origin
            );
            n += 1;
        }
    }
    println!("{n} plain texts given as visible_ansi: all Unsupported(NotAnsi)");
    let reads: usize = common::load_all()
        .iter()
        .map(|c| {
            c.reads.contains_key(&ReadKind::VisibleAnsi) as usize
                + c.reads.contains_key(&ReadKind::Detection) as usize
        })
        .sum();
    assert_eq!(n, reads);
    assert!(n > 1000);
}

#[test]
fn stripped_claude_working_screens_would_pass_the_box_alone() {
    // Why the refusal above matters: with the P_ANSI box run on plain text (here put under a
    // plain read kind so that the engine runs it), the working screens with an empty composer
    // match, because the grey `❯` is the only sign of the turn that the box looks at.
    let mut box_set = common::builtin_set("claude");
    box_set.reads.retain(|r| r.read == ReadKind::VisibleAnsi);
    box_set.reads[0].read = ReadKind::Detection;
    box_set.reads[0].busy.clear();
    let box_set = CompiledSet::new(&box_set).unwrap();
    let mut matched = Vec::new();
    for c in load("claude") {
        let Some(a) = c.reads.get(&ReadKind::VisibleAnsi) else {
            continue;
        };
        if !(c.state == "working" || c.state == "working-auto" || c.state == "dead-after-exit") {
            continue;
        }
        let p = strip_sgr(&a.replace("\r\n", "\n")).into_owned();
        if box_set
            .check(&Read::new(ReadKind::Detection, &p))
            .is_empty()
        {
            matched.push(c.state.clone());
        }
    }
    println!(
        "stripped working/dead screens the box alone accepts: {}",
        matched.len()
    );
    // 29 working, 16 working-auto and the dead-after-exit frame
    assert_eq!(matched.len(), 29 + 16 + 1);
}

// ---- finding: a running Claude turn with the `❯` in the default colour

/// The composer line of a Claude working screen whose composer is empty: grey `❯` and NBSP,
/// alone or followed by a dim hint (`Press up to edit queued messages`).
const GREY_PROMPT: &str = "\x1b[0m\x1b[38;2;153;153;153m❯\u{a0}";

/// The same line with the `❯` in the default colour, as on a resting screen; `None` when the
/// line is not an empty grey composer (a draft is in it).
fn recolour(line: &str) -> Option<String> {
    let rest = line.strip_prefix(GREY_PROMPT)?;
    if rest == "\x1b[0m" {
        Some("❯\u{a0}".to_string())
    } else if rest.starts_with("\x1b[0m\x1b[2m") {
        Some(format!("❯\u{a0}{rest}"))
    } else {
        None
    }
}

#[test]
fn claude_working_with_a_default_colour_prompt_is_busy() {
    let set = CompiledSet::new(&common::builtin_set("claude")).unwrap();
    let mut n = 0;
    for c in load("claude") {
        if !c.state.starts_with("working") {
            continue;
        }
        let Some(a) = c.reads.get(&ReadKind::VisibleAnsi) else {
            continue;
        };
        let a = a.replace("\r\n", "\n");
        if !a.split('\n').any(|l| recolour(l).is_some()) {
            continue; // a draft is in the composer
        }
        let recoloured: String = a
            .split('\n')
            .map(|l| recolour(l).unwrap_or_else(|| l.to_string()))
            .collect::<Vec<_>>()
            .join("\n");
        let ex = set.explain(&Read::new(ReadKind::VisibleAnsi, &recoloured));
        // the box alone now says empty: only BUSY stands in the way
        assert_eq!(ex.empty, vec![("P_ANSI".to_string(), true)], "{}", c.origin);
        assert_eq!(ex.verdict, Verdict::NotEmpty(Reason::Busy), "{}", c.origin);
        n += 1;
    }
    println!("{n} working screens with the prompt recoloured: all NotEmpty(Busy)");
    // working 29, working-auto 16, working-queued 5
    assert_eq!(n, 50);
}

// ---- finding: a dialog drawn below an empty composer

#[test]
fn a_dialog_below_an_empty_claude_composer_is_not_empty() {
    let nb = "❯\u{a0}";
    let footers: [&[&str]; 3] = [
        &["  ❯ 1. Yes", "    2. No"],
        &["╭──────────────╮", "│ Allow this?  │", "╰──────────────╯"],
        &[
            " Do you want to proceed?",
            " Enter to confirm · Esc to cancel",
        ],
    ];
    for footer in footers {
        let a = claude_ansi(&[], nb, footer);
        assert_eq!(
            check("claude", ReadKind::VisibleAnsi, &a),
            Verdict::NotEmpty(Reason::Dialog),
            "{footer:?}"
        );
        assert_eq!(
            check("claude", ReadKind::Detection, &plain(&a)),
            Verdict::NotEmpty(Reason::Dialog),
            "{footer:?}"
        );
    }
}

#[test]
fn a_dialog_or_menu_below_an_empty_pi_composer_is_not_empty() {
    let gate = [
        " → Yes",
        "   No",
        " ↑↓ navigate  enter select  escape cancel",
    ];
    assert_eq!(
        check("pi", ReadKind::Detection, &pi_detection(&[], &gate)),
        Verdict::NotEmpty(Reason::Dialog)
    );
    assert_eq!(
        check("pi", ReadKind::VisibleAnsi, &pi_ansi(&[], &gate)),
        Verdict::NotEmpty(Reason::Dialog)
    );
    let menu = ["→ settings        Open settings menu", "  (1/50)"];
    assert_eq!(
        check("pi", ReadKind::Detection, &pi_detection(&[], &menu)),
        Verdict::NotEmpty(Reason::Menu)
    );
    assert_eq!(
        check("pi", ReadKind::VisibleAnsi, &pi_ansi(&[], &menu)),
        Verdict::NotEmpty(Reason::Menu)
    );
    // Pi's Working rule above a full box
    let w = ["── ⠋ Working ──────────────"];
    assert_eq!(
        check("pi", ReadKind::Detection, &pi_detection(&w, &PI_FOOTER)),
        Verdict::NotEmpty(Reason::Busy)
    );
    // an arrow line in the model's answer above the box does not block
    let above = ["→ a line of the model's answer"];
    assert!(check("pi", ReadKind::Detection, &pi_detection(&above, &PI_FOOTER)).is_empty());
}

// ---- finding: a status passed with a Claude or Pi read is honoured

#[test]
fn a_non_resting_status_is_honoured_for_every_set() {
    let nb = "❯\u{a0}";
    let a = claude_ansi(&[], nb, &[CLAUDE_FOOTER]);
    let screens = [
        ("claude", ReadKind::VisibleAnsi, a.clone()),
        ("claude", ReadKind::Detection, plain(&a)),
        ("pi", ReadKind::Detection, pi_detection(&[], &PI_FOOTER)),
        ("pi", ReadKind::VisibleAnsi, pi_ansi(&[], &PI_FOOTER)),
        ("codex", ReadKind::VisibleAnsi, hand::codex_idle()),
    ];
    for (h, k, t) in &screens {
        let base = Read::new(*k, t);
        let with = |s: &'static str| check_builtin(h, version(h), &base.with_status(s));
        assert!(with("idle").is_empty(), "{h} {k:?} idle");
        assert!(with("done").is_empty(), "{h} {k:?} done");
        assert_eq!(
            with("working"),
            Verdict::NotEmpty(Reason::Busy),
            "{h} {k:?}"
        );
        assert_eq!(
            with("blocked"),
            Verdict::NotEmpty(Reason::Dialog),
            "{h} {k:?}"
        );
        for s in ["unknown", "", "Idle", "idle "] {
            assert_eq!(
                with(s),
                Verdict::NotEmpty(Reason::UnknownLayout),
                "{h} {k:?} {s:?}"
            );
        }
        // a missing status: allowed for Claude and Pi, required for Codex
        let none = check_builtin(h, version(h), &base);
        if *h == "codex" {
            assert_eq!(none, Verdict::Unsupported(Unsupported::StatusRequired));
        } else {
            assert!(none.is_empty(), "{h} {k:?} no status");
        }
    }
}

// ---- finding: the gap is easy to miss with is_empty()

#[test]
fn the_gap_is_visible_in_the_api() {
    let a = claude_ansi(&[], "❯\u{a0}", &[CLAUDE_FOOTER]);
    let v = check("claude", ReadKind::VisibleAnsi, &a);
    assert!(v.is_empty());
    assert!(!v.is_empty_strict());
    assert_eq!(v.known_gap(), Some(KnownGap::WhitespaceOnlyDraft));
    let v = check("codex", ReadKind::VisibleAnsi, &hand::codex_idle());
    assert!(v.is_empty() && v.is_empty_strict());
    assert_eq!(v.known_gap(), None);
    let v = Verdict::NotEmpty(Reason::Busy);
    assert!(!v.is_empty() && !v.is_empty_strict());
    assert_eq!(v.known_gap(), None);
}

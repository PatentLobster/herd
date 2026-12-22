//! The main proof: every capture, every read kind it has, judged against its state label with
//! the built-in patterns. Pure Rust; prints the table with `cargo test -- --nocapture`.

mod common;

use std::collections::BTreeMap;

use common::{evaluate, load, Outcome, Provenance, Row};
use herd_composer::{CompiledSet, ReadKind};

#[derive(Default)]
struct Tally {
    n: usize,
    empty: usize,
    fp: usize,
    fn_: usize,
    gap: usize,
    reason: usize,
    support: usize,
    unsupported: usize,
}

fn table(rows: &[Row]) -> BTreeMap<(String, ReadKind, String, String), Tally> {
    let mut t: BTreeMap<(String, ReadKind, String, String), Tally> = BTreeMap::new();
    for r in rows {
        let e = t
            .entry((
                r.harness.to_string(),
                r.read,
                r.state.clone(),
                r.size.clone(),
            ))
            .or_default();
        e.n += 1;
        e.empty += r.verdict.is_empty() as usize;
        e.unsupported += matches!(r.verdict, herd_composer::Verdict::Unsupported(_)) as usize;
        match r.outcome {
            Outcome::Right => {}
            Outcome::FalsePositive => e.fp += 1,
            Outcome::FalseNegative => e.fn_ += 1,
            Outcome::GapAccepted => e.gap += 1,
            Outcome::WrongReason => e.reason += 1,
            Outcome::WrongSupport => e.support += 1,
        }
    }
    t
}

fn run(harness: &'static str) -> Vec<Row> {
    let set = CompiledSet::new(&common::builtin_set(harness)).expect("built-in set compiles");
    evaluate(&set, &load(harness))
}

fn report_and_check(harness: &'static str) {
    let rows = run(harness);
    let t = table(&rows);
    println!("\n{harness}: {} verdicts", rows.len());
    println!(
        "{:<13} {:<28} {:<7} {:>3} {:>5} {:>3} {:>3} {:>3} {:>6} {:>5}",
        "read", "state", "size", "n", "empty", "FP", "FN", "gap", "reason", "unsup"
    );
    for ((_, read, state, size), x) in &t {
        println!(
            "{:<13} {:<28} {:<7} {:>3} {:>5} {:>3} {:>3} {:>3} {:>6} {:>5}",
            read.as_str(),
            state,
            size,
            x.n,
            x.empty,
            x.fp,
            x.fn_,
            x.gap,
            x.reason,
            x.unsupported
        );
    }
    let bad: Vec<&Row> = rows
        .iter()
        .filter(|r| !matches!(r.outcome, Outcome::Right | Outcome::GapAccepted))
        .collect();
    for r in &bad {
        println!(
            "  MISMATCH {:?}: {} {} {} {} -> {:?}",
            r.outcome,
            r.read.as_str(),
            r.state,
            r.size,
            r.origin,
            r.verdict
        );
    }
    let count = |o: Outcome| rows.iter().filter(|r| r.outcome == o).count();
    println!(
        "{harness}: false positives {}, false negatives {}, named-gap acceptances {}, wrong reasons {}, wrong support {}",
        count(Outcome::FalsePositive),
        count(Outcome::FalseNegative),
        count(Outcome::GapAccepted),
        count(Outcome::WrongReason),
        count(Outcome::WrongSupport)
    );
    assert_eq!(
        count(Outcome::FalsePositive),
        0,
        "{harness}: false positives"
    );
    assert_eq!(
        count(Outcome::FalseNegative),
        0,
        "{harness}: false negatives"
    );
    assert_eq!(count(Outcome::WrongSupport), 0, "{harness}: wrong support");
    assert_eq!(count(Outcome::WrongReason), 0, "{harness}: wrong reasons");
}

#[test]
fn claude_code_2_1_325_every_capture_matches_its_label() {
    report_and_check("claude");
}

#[test]
fn codex_0_154_0_every_capture_matches_its_label() {
    report_and_check("codex");
}

#[test]
fn pi_1_6_1_every_capture_matches_its_label() {
    report_and_check("pi");
}

/// The claims split by source: the screen files saved in the live runs (Claude's 162 ANSI reads
/// and their stripped stand-ins, Pi's 154 real-model captures) against the reads found in session
/// scratch directories.
#[test]
fn claims_per_source() {
    #[derive(Default)]
    struct Count {
        n: usize,
        empty: usize,
        fp: usize,
        fneg: usize,
        gap: usize,
    }
    let mut per: BTreeMap<(&str, Provenance), Count> = BTreeMap::new();
    for h in ["claude", "codex", "pi"] {
        for r in run(h) {
            let e = per.entry((h, r.provenance)).or_default();
            e.n += 1;
            e.empty += r.verdict.is_empty() as usize;
            e.fp += (r.outcome == Outcome::FalsePositive) as usize;
            e.fneg += (r.outcome == Outcome::FalseNegative) as usize;
            e.gap += (r.outcome == Outcome::GapAccepted) as usize;
        }
    }
    println!(
        "\n{:<8} {:<14} {:>6} {:>6} {:>3} {:>3} {:>4}",
        "harness", "source", "reads", "empty", "FP", "FN", "gap"
    );
    for ((h, p), c) in &per {
        println!(
            "{h:<8} {:<14} {:>6} {:>6} {:>3} {:>3} {:>4}",
            p.as_str(),
            c.n,
            c.empty,
            c.fp,
            c.fneg,
            c.gap
        );
        assert_eq!((c.fp, c.fneg), (0, 0), "{h} {}", p.as_str());
    }
    // what each source holds (reads, all kinds; Claude's `visible` is the stripped stand-in)
    assert_eq!(per[&("claude", Provenance::SpikeFixture)].n, 162 * 2);
    assert_eq!(per[&("pi", Provenance::SpikeFixture)].n, 154 * 2);
    assert!(!per.contains_key(&("codex", Provenance::SpikeFixture)));
}

/// The fixture must hold what the reports counted, so a lost capture cannot pass unnoticed.
#[test]
fn fixture_counts() {
    let count =
        |h: &'static str, k: ReadKind| load(h).iter().filter(|c| c.reads.contains_key(&k)).count();
    // Claude: the 162 captures of claude-2.1.325-screens.jsonl plus the verifier's 104 ANSI reads
    assert_eq!(count("claude", ReadKind::VisibleAnsi), 162 + 104);
    // Claude detection reads: 163 of the runner's, 102 of the verifier's
    assert_eq!(count("claude", ReadKind::Detection), 163 + 102);
    // Codex ANSI reads: the runner's 40 and the verifier's 128
    assert_eq!(count("codex", ReadKind::VisibleAnsi), 40 + 128);
    // Pi: the 154 real-model captures, the verifier's 84, and 10 stub screens (detection only)
    assert_eq!(count("pi", ReadKind::Detection), 154 + 84 + 10);
    assert_eq!(count("pi", ReadKind::VisibleAnsi), 154 + 84);
}

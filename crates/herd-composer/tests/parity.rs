//! The port against the Python prototypes, capture by capture.
//!
//! `tests/fixtures/prototype-results.jsonl` holds what the prototypes said about every read of
//! every capture (written by `tests/python/reference.py`). The first test compares the port with
//! that file and needs nothing but Rust. The second runs the prototypes again with `python3 -I`
//! and requires the same output; it skips when python3 or the prototype files are missing.

mod common;

use std::collections::HashMap;
use std::fs;
use std::process::Command;

use common::{builtin_set, fixture_dir, load, read_of};
use herd_composer::{CompiledSet, PatternSet, ReadKind, ReadRules, View};
use serde_json::Value;

/// Codex has tested patterns for the ANSI read only. The prototype also ran its plain and busy
/// patterns on the plain reads; to compare the regex engines there too, this set applies the
/// same two patterns to the plain reads.
fn codex_plain_reads_set() -> PatternSet {
    let mut set = builtin_set("codex");
    let ansi = set.reads[0].clone();
    let plain = |read| {
        let pick = |name: &str, list: &[herd_composer::Check]| {
            let mut c = list.iter().find(|c| c.name == name).unwrap().clone();
            c.on = View::AsRead;
            c
        };
        let busy: Vec<herd_composer::Check> = ansi.busy.iter().map(|r| r.check.clone()).collect();
        ReadRules {
            read,
            empty: vec![pick("codex_plain", &ansi.empty)],
            busy: vec![herd_composer::ReasonRule {
                reason: herd_composer::Reason::Busy,
                check: pick("codex_busy", &busy),
            }],
            known_gap: None,
            reasons: Vec::new(),
        }
    };
    set.reads = vec![plain(ReadKind::Visible), plain(ReadKind::Detection)];
    set
}

/// Claude's `visible` read is not offered (never captured as such). The prototype evaluated
/// P_TEXT and BUSY on the SGR-stripped ANSI read; to keep comparing the engines there, this set
/// runs the detection rules on the fixture's stripped stand-in.
fn claude_plain_view_set() -> PatternSet {
    let mut set = builtin_set("claude");
    set.reads.retain(|r| r.read == ReadKind::Detection);
    set.reads[0].read = ReadKind::Visible;
    set
}

fn golden() -> Vec<Value> {
    fs::read_to_string(fixture_dir().join("prototype-results.jsonl"))
        .expect("prototype-results.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn port_agrees_with_the_prototypes_on_every_capture() {
    let sets: HashMap<&str, CompiledSet> = ["claude", "codex", "pi"]
        .iter()
        .map(|h| (*h, CompiledSet::new(&builtin_set(h)).unwrap()))
        .collect();
    let codex_plain = CompiledSet::new(&codex_plain_reads_set()).unwrap();
    let claude_plain = CompiledSet::new(&claude_plain_view_set()).unwrap();
    let captures: HashMap<(&str, usize), common::Capture> = common::FILES
        .iter()
        .flat_map(|(h, _)| load(h))
        .map(|c| ((c.file, c.line), c))
        .collect();

    let mut compared = 0;
    let mut per_source: HashMap<(&str, &str), usize> = HashMap::new();
    let mut differences = Vec::new();
    let mut tightened: HashMap<&str, usize> = HashMap::new();
    for g in golden() {
        let file = g["file"].as_str().unwrap();
        let line = g["line"].as_u64().unwrap() as usize;
        let kind = ReadKind::parse(g["read"].as_str().unwrap()).unwrap();
        let c = &captures[&(
            common::FILES.iter().find(|(_, f)| *f == file).unwrap().1,
            line,
        )];
        let text = c.reads.get(&kind).expect("read present in fixture");
        let read = read_of(c, kind, text);
        let set = if c.harness == "codex" && kind != ReadKind::VisibleAnsi {
            &codex_plain
        } else if c.harness == "claude" && kind == ReadKind::Visible {
            &claude_plain
        } else {
            &sets[c.harness]
        };
        let ex = set.explain(&read);
        let rust: HashMap<&str, bool> = ex
            .empty
            .iter()
            .chain(ex.busy.iter())
            .map(|(n, m)| (n.as_str(), *m))
            .collect();
        for (name, want) in g["checks"].as_object().unwrap() {
            let got = rust.get(name.as_str()).copied();
            if got != want.as_bool() {
                differences.push(format!(
                    "{file}:{line} {} {name}: python {want}, rust {got:?}",
                    kind.as_str()
                ));
            }
        }
        // Verdict level. The deliberate differences: the crate's added must-not-match checks
        // (every busy check the prototype did not have on this read). They can only tighten.
        let py_empty = g["empty"].as_bool().unwrap();
        let checks = g["checks"].as_object().unwrap();
        let added: Vec<&str> = ex
            .busy
            .iter()
            .filter(|(n, m)| {
                // reference.py also runs codex_prompt_just_sent (as a second engine), but it is
                // the crate's addition, not a prototype check
                *m && (!checks.contains_key(n.as_str()) || n == "codex_prompt_just_sent")
            })
            .map(|(n, _)| n.as_str())
            .collect();
        let addition = !added.is_empty();
        let want = py_empty && !addition;
        if py_empty && addition {
            for n in &added {
                *tightened.entry(c.harness).or_default() += 1;
                println!(
                    "  tightened by {n}: {file}:{line} {} {}",
                    kind.as_str(),
                    c.state
                );
            }
        }
        if ex.verdict.is_empty() != want {
            differences.push(format!(
                "{file}:{line} {}: python empty={py_empty}, rust {:?}",
                kind.as_str(),
                ex.verdict
            ));
        }
        compared += 1;
        *per_source
            .entry((c.harness, common::provenance(c, kind).as_str()))
            .or_default() += 1;
    }
    // every read of every capture is in the golden file
    let reads: usize = captures.values().map(|c| c.reads.len()).sum();
    println!(
        "compared {compared} reads with the prototypes; {} differences; the crate's additions tightened {tightened:?}",
        differences.len()
    );
    let mut sources: Vec<_> = per_source.iter().collect();
    sources.sort();
    for ((h, p), n) in sources {
        println!("  {h} {p}: {n} reads compared");
    }
    for d in &differences {
        println!("  {d}");
    }
    assert_eq!(compared, reads, "golden file does not cover every read");
    assert!(differences.is_empty());
    // codex_prompt_just_sent changes exactly one capture (turn-submitted); the Claude and Pi
    // additions (BUSY on the ANSI read, the dialog and menu checks below the box, Pi's Working
    // rule) change none: they match no read the prototypes judged empty
    assert_eq!(tightened.get("codex"), Some(&1));
    assert_eq!(tightened.get("claude"), None);
    assert_eq!(tightened.get("pi"), None);
}

#[test]
fn python_prototypes_still_give_the_recorded_results() {
    let script =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/python/reference.py");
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
        "reference.py failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let now = String::from_utf8(out.stdout).unwrap();
    let recorded = fs::read_to_string(fixture_dir().join("prototype-results.jsonl")).unwrap();
    let (a, b): (Vec<&str>, Vec<&str>) = (now.lines().collect(), recorded.lines().collect());
    assert_eq!(
        a.len(),
        b.len(),
        "line count differs from the recorded results"
    );
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        assert_eq!(x, y, "line {i} differs from the recorded results");
    }
    println!(
        "python3 -I reference.py: {} lines, identical to the recorded results",
        a.len()
    );
}

/// Codex's busy and plain patterns were tested on the plain visible read. The crate runs them on
/// the SGR-stripped ANSI read instead, so one read serves all three patterns. On every capture
/// that has both reads (the verifier's 128) the two give the same answers.
#[test]
fn codex_patterns_on_the_stripped_ansi_read_equal_the_plain_read() {
    let ansi_set = CompiledSet::new(&builtin_set("codex")).unwrap();
    let plain_set = CompiledSet::new(&codex_plain_reads_set()).unwrap();
    let mut both = 0;
    let mut busy_seen = 0;
    for c in load("codex") {
        let (Some(a), Some(v)) = (
            c.reads.get(&ReadKind::VisibleAnsi),
            c.reads.get(&ReadKind::Visible),
        ) else {
            continue;
        };
        let ea = ansi_set.explain(&read_of(&c, ReadKind::VisibleAnsi, a));
        let ev = plain_set.explain(&read_of(&c, ReadKind::Visible, v));
        let get = |e: &herd_composer::Explain, n: &str| {
            e.empty
                .iter()
                .chain(e.busy.iter())
                .find(|(x, _)| x == n)
                .map(|(_, m)| *m)
                .unwrap()
        };
        for name in ["codex_plain", "codex_busy"] {
            assert_eq!(get(&ea, name), get(&ev, name), "{} {name}", c.origin);
        }
        busy_seen += get(&ea, "codex_busy") as usize;
        both += 1;
    }
    println!("{both} captures with both reads; busy line on {busy_seen}; same answers on all");
    assert_eq!(both, 128);
}

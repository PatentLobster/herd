//! Measures what one check costs. `cargo run --release --example cost`.
//!
//! For every harness and read kind: compile time of the built-in set, and the time of one
//! `check` over every capture in tests/fixtures (repeated, then divided), plus the slowest
//! single capture.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use herd_composer::{builtin_sets, CompiledSet, Read};
use serde_json::Value;

fn main() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let rounds = 200;
    println!("{rounds} rounds over every capture; times are per check");
    println!(
        "{:<8} {:<13} {:>5} {:>10} {:>11} {:>11} {:>9}",
        "harness", "read", "reads", "avg bytes", "mean", "slowest", "compile"
    );
    for (harness, file) in [
        ("claude", "claude-2.1.325.jsonl"),
        ("codex", "codex-0.154.0.jsonl"),
        ("pi", "pi-1.6.1.jsonl"),
    ] {
        let set = builtin_sets()
            .into_iter()
            .find(|s| s.harness == harness)
            .unwrap();
        let t0 = Instant::now();
        let compiled = CompiledSet::new(&set).unwrap();
        let compile = t0.elapsed();
        let lines = fs::read_to_string(dir.join(file)).unwrap();
        let recs: Vec<Value> = lines
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        for kind in compiled.read_kinds() {
            let mut reads: Vec<(String, Option<String>)> = Vec::new();
            for r in &recs {
                let status = r
                    .get("herdr_status")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let text = r
                    .get(kind.as_str())
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(t) = text {
                    reads.push((t, status));
                }
            }
            let bytes: usize = reads.iter().map(|(t, _)| t.len()).sum();
            let mut slowest = Duration::ZERO;
            let t0 = Instant::now();
            for _ in 0..rounds {
                for (t, s) in &reads {
                    let one = Instant::now();
                    let read = Read {
                        kind,
                        text: t,
                        herdr_status: s.as_deref(),
                    };
                    std::hint::black_box(compiled.check(&read));
                    slowest = slowest.max(one.elapsed());
                }
            }
            let mean = t0.elapsed() / (rounds * reads.len()) as u32;
            println!(
                "{:<8} {:<13} {:>5} {:>10} {:>9.1}us {:>9.1}us {:>7.2}ms",
                harness,
                kind.as_str(),
                reads.len(),
                bytes / reads.len(),
                mean.as_secs_f64() * 1e6,
                slowest.as_secs_f64() * 1e6,
                compile.as_secs_f64() * 1e3
            );
        }
    }
}

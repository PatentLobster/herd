//! The line-based re-expression of Claude's `P_ANSI` and `P_TEXT` on screens built to hit its
//! edges: footer length, rule lines in the footer, whitespace after the bottom rule, hints, grey
//! prompts. Hand-picked cases are asserted in pure Rust; 20,000 generated screens are compared
//! with the Python prototype when python3 and the prototype files are there.

mod common;

use std::io::Write;
use std::process::{Command, Stdio};

use herd_composer::{CompiledSet, Read, ReadKind};

fn sets() -> (CompiledSet, CompiledSet) {
    let claude = common::builtin_set("claude");
    let mut ansi = claude.clone();
    ansi.reads.retain(|r| r.read == ReadKind::VisibleAnsi);
    // The box on its own, on any text: the engine refuses a `visible_ansi` read without SGR
    // codes, and half of the generated screens are plain, so the P_ANSI box is put under a
    // plain read kind here. Only the empty check: the busy checks are not part of the box.
    ansi.reads[0].read = ReadKind::Detection;
    ansi.reads[0].busy.clear();
    let mut text = claude;
    text.reads.retain(|r| r.read == ReadKind::Detection);
    text.reads[0].busy.clear();
    (
        CompiledSet::new(&ansi).unwrap(),
        CompiledSet::new(&text).unwrap(),
    )
}

fn p_ansi(set: &CompiledSet, t: &str) -> bool {
    set.explain(&Read::new(ReadKind::Detection, t))
        .empty
        .first()
        .is_some_and(|e| e.1)
}

fn p_text(set: &CompiledSet, t: &str) -> bool {
    set.explain(&Read::new(ReadKind::Detection, t))
        .empty
        .first()
        .is_some_and(|e| e.1)
}

const RULE: &str = "────────";

fn screen(composer: &str, bottom_rest: &str, footer: &[&str]) -> String {
    let mut s = format!("transcript\n{RULE}── name ─\n{composer}\n{RULE}{bottom_rest}");
    for f in footer {
        s.push('\n');
        s.push_str(f);
    }
    s
}

#[test]
fn hand_picked_edges() {
    let (a, t) = sets();
    let nb = "❯\u{a0}";
    let eight = ["f"; 8];
    let nine = ["f"; 9];
    let cases: Vec<(String, bool, bool, &str)> = vec![
        (screen(nb, "", &[]), true, true, "no footer"),
        (screen(nb, "", &eight), true, true, "8 footer lines"),
        (screen(nb, "", &nine), false, false, "9 footer lines"),
        (
            screen(
                nb,
                "",
                &[
                    "f", "f", "f", "f", "f", "f", "f", "f", "", " ", "\u{a0}", "",
                ],
            ),
            true,
            true,
            "8 lines then blanks",
        ),
        (
            screen(nb, "", &["f", RULE]),
            false,
            false,
            "rule line in the footer",
        ),
        (
            screen(nb, "", &["f", " ────────"]),
            true,
            true,
            "indented rule in the footer",
        ),
        (
            screen(nb, "", &["f", "\x1b[0m────────"]),
            false,
            true,
            "SGR rule in the footer",
        ),
        (
            screen(nb, "\u{a0}", &[]),
            true,
            true,
            "NBSP after the bottom rule, nothing after",
        ),
        (
            screen(nb, "\u{a0}", &["", " "]),
            true,
            true,
            "NBSP after the bottom rule, blank lines after",
        ),
        (
            screen(nb, "\u{a0}", &["f"]),
            false,
            false,
            "NBSP after the bottom rule, then a footer",
        ),
        (
            screen(nb, " \t ", &["f"]),
            true,
            true,
            "blanks after the bottom rule, then a footer",
        ),
        (
            screen(nb, "x", &[]),
            false,
            false,
            "text after the bottom rule",
        ),
        (
            screen(nb, "\x1b[0m", &["f"]),
            true,
            false,
            "SGR after the bottom rule",
        ),
        (
            screen("\x1b[0m❯\u{a0}", "", &[]),
            true,
            false,
            "reset before the prompt",
        ),
        (
            screen("\x1b[38;2;153;153;153m❯\u{a0}", "", &[]),
            false,
            false,
            "grey prompt",
        ),
        (
            screen("❯\u{a0}\x1b[0m\x1b[2mTry this\x1b[0m", "", &[]),
            true,
            false,
            "dim hint",
        ),
        (
            screen("❯\u{a0}\x1b[0m\x1b[2mTry\x1b[0m more", "", &[]),
            false,
            false,
            "dim hint then text",
        ),
        (screen("❯\u{a0}text", "", &[]), false, false, "typed text"),
        (
            screen("❯ ", "", &[]),
            false,
            true,
            "plain space instead of NBSP",
        ),
        (screen("❯", "", &[]), false, true, "prompt alone"),
        (
            screen("❯\u{a0} \t", "", &[]),
            true,
            true,
            "trailing blanks (the spaces gap)",
        ),
        (
            format!("{RULE}\n{nb}\n{RULE}"),
            true,
            true,
            "box at the very start, no newline at the end",
        ),
        (format!("{RULE}\n{nb}\n"), false, false, "no bottom rule"),
        (
            format!("───────\n{nb}\n{RULE}"),
            false,
            false,
            "top rule of 7",
        ),
    ];
    for (s, want_a, want_t, what) in &cases {
        assert_eq!(p_ansi(&a, s), *want_a, "P_ANSI {what}: {s:?}");
        assert_eq!(p_text(&t, s), *want_t, "P_TEXT {what}: {s:?}");
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[(self.next() % xs.len() as u64) as usize]
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn generated(n: usize) -> Vec<String> {
    let rules = [
        "────────",
        "──────────────────── name ─",
        "\x1b[0m\x1b[38;2;136;136;136m────────────\x1b[0m",
        "\x1b[2m────────",
        "───────",
        "  ────────",
        "────────x",
        "\x1b[0m────────── v-a ─\x1b[0m",
    ];
    let composers = [
        "❯\u{a0}",
        "\x1b[0m❯\u{a0}",
        "\x1b[0m\x1b[0m❯\u{a0}",
        "\x1b[38;2;153;153;153m❯\u{a0}",
        "❯\u{a0}\x1b[0m\x1b[2mTry \"fix lint errors\"\x1b[0m",
        "❯\u{a0}\x1b[0m\x1b[2mTry\x1b[0m  ",
        "❯\u{a0}\x1b[0m\x1b[2m\x1b[0m",
        "❯\u{a0}\x1b[0m\x1b[2mA\x1b[0mB",
        "❯\u{a0}text",
        "❯\u{a0} \t",
        "❯ ",
        "❯",
        "❯  ",
        "! ",
        "❯\u{a0}\u{a0}",
    ];
    let rests = [
        "",
        "",
        "",
        "",
        "",
        "",
        " ",
        "\t",
        "\u{a0}",
        "x",
        "\x1b[0m",
        "\x1b[0m  ",
        " \u{2028}",
        "\u{3000}",
    ];
    let footers = [
        "",
        " ",
        "\u{a0}",
        "  ? for shortcuts",
        "────────",
        "\x1b[0m────────",
        " ────────",
        "\u{3000}",
        "x",
        "\x1b[2m  esc to interrupt\x1b[0m",
        "──────",
    ];
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let mut lines: Vec<String> = Vec::new();
        for _ in 0..rng.below(3) {
            // (lines above the box)
            lines.push(rng.pick(&footers).to_string());
        }
        lines.push(rng.pick(&rules).to_string());
        if rng.below(20) != 0 {
            // the first three composers (the empty forms) half of the time
            let c = if rng.below(2) == 0 {
                rng.pick(&composers[..3])
            } else {
                rng.pick(&composers)
            };
            lines.push(c.to_string());
        }
        lines.push(format!("{}{}", rng.pick(&rules), rng.pick(&rests)));
        for _ in 0..rng.below(12) {
            lines.push(rng.pick(&footers).to_string());
        }
        let mut s = lines.join("\n");
        // half of them as plain text, the form P_TEXT is for
        if rng.below(2) == 0 {
            s = herd_composer::strip_sgr(&s).into_owned();
        }
        match rng.below(4) {
            0 => s.push('\n'),
            1 => s.push_str("\n\n"),
            _ => {}
        }
        out.push(s);
    }
    out
}

#[test]
fn generated_screens_agree_with_the_python_prototype() {
    let (a, t) = sets();
    let screens = generated(20_000);
    let script =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/python/reference.py");
    let child = Command::new("python3")
        .arg("-I")
        .arg(&script)
        .arg("claude-box")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut child) = child else {
        println!("SKIPPED: python3 not runnable");
        return;
    };
    let mut input = String::new();
    for s in &screens {
        input.push_str(&serde_json::to_string(s).unwrap());
        input.push('\n');
    }
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    if out.status.code() == Some(77) {
        println!("SKIPPED: {}", String::from_utf8_lossy(&out.stderr).trim());
        return;
    }
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let results: Vec<serde_json::Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(results.len(), screens.len());
    let (mut diffs, mut matched_a, mut matched_t) = (0, 0, 0);
    for (s, r) in screens.iter().zip(&results) {
        let (ra, rt) = (p_ansi(&a, s), p_text(&t, s));
        matched_a += ra as usize;
        matched_t += rt as usize;
        if ra != r["P_ANSI"].as_bool().unwrap() || rt != r["P_TEXT"].as_bool().unwrap() {
            diffs += 1;
            println!("DIFF rust P_ANSI={ra} P_TEXT={rt}, python {r}: {s:?}");
        }
    }
    println!(
        "{} generated screens: P_ANSI matched {matched_a}, P_TEXT matched {matched_t}, {diffs} differences",
        screens.len()
    );
    assert_eq!(diffs, 0);
    // the generator must reach both outcomes often enough to mean something
    assert!(matched_a > 1000 && matched_a < screens.len() - 1000);
    assert!(matched_t > 500 && matched_t < screens.len() - 500);
}

//! Rules: no code of herd's own crates reads the live herdr's
//! environment; the pane variable is read in one place; herdr-probe's guard is intact.

use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().and_then(|x| x.to_str()) == Some("rs") {
            out.push(p);
        }
    }
}

/// A comment line that forbids what it names.
fn forbidding_comment(line: &str) -> bool {
    let t = line.trim_start();
    let comment = t.starts_with("//");
    let lower = t.to_lowercase();
    comment
        && [
            "never",
            "no ",
            "not",
            "forbid",
            "only to refuse",
            "must not",
        ]
        .iter()
        .any(|w| lower.contains(w))
}

fn comment(line: &str) -> bool {
    line.trim_start().starts_with("//")
}

#[test]
fn a0_no_code_reads_live_herdr_env() {
    // The names are built here so this file does not hold them itself.
    let socket_var = ["HERDR", "SOCKET", "PATH"].join("_");
    let session_var = ["HERDR", "SESSION"].join("_");
    let pane_var = ["HERDR", "PANE", "ID"].join("_");
    let crates = [
        "herd-protocol",
        "herd-profile",
        "herd-store",
        "herd-observe",
        "herd-exec",
        "herdd",
        "herd",
    ];
    let root = workspace();
    let ctx = std::fs::canonicalize(root.join("crates/herd/src/ctx.rs")).unwrap();
    let mut files = Vec::new();
    for c in crates {
        rs_files(&root.join("crates").join(c).join("src"), &mut files);
        rs_files(&root.join("crates").join(c).join("tests"), &mut files);
    }
    assert!(
        files.len() > 40,
        "the scan found the sources ({} files)",
        files.len()
    );
    let mut bad = Vec::new();
    let mut pane_reads = Vec::new();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap();
        for (n, line) in text.lines().enumerate() {
            for var in [&socket_var, &session_var] {
                if line.contains(var.as_str()) && !forbidding_comment(line) {
                    bad.push(format!("{}:{}: {line}", f.display(), n + 1));
                }
            }
            if line.contains(pane_var.as_str()) && !comment(line) {
                pane_reads.push((std::fs::canonicalize(f).unwrap(), n + 1, line.to_string()));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "the live herdr's variables are named in code:\n{}",
        bad.join("\n")
    );
    assert!(!pane_reads.is_empty(), "ctx.rs reads the pane variable");
    for (f, n, line) in &pane_reads {
        assert_eq!(
            f,
            &ctx,
            "the pane variable is read outside herd::ctx at {}:{n}: {line}",
            f.display()
        );
    }
    // herdr-probe's guard still exists (never removed or weakened to make a test pass).
    let probe =
        std::fs::read_to_string(root.join("crates/herdr-client/src/bin/herdr-probe.rs")).unwrap();
    assert!(
        probe.contains("fn protected_sockets("),
        "herdr-probe's protected_sockets guard is gone"
    );
    assert!(
        probe.contains(&socket_var) && probe.contains(&session_var),
        "the guard names both variables"
    );
}

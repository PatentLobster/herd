//! `STATE/log.jsonl`: one line per `new`, `touch`, `add`, `rm` and `restore`, for other
//! programs to follow. No page content is ever written here.

use serde_json::Value;
use std::io::Write;
use std::path::Path;

/// Append one line. The line is written with a single `write` on a file opened for appending,
/// so two processes do not mix their lines.
pub fn append(state: &Path, entry: &Value) -> std::io::Result<()> {
    std::fs::create_dir_all(state)?;
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(state.join("log.jsonl"))?;
    file.write_all(&line)
}

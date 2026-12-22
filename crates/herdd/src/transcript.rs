//! Reading a harness's own session files into tokens per model (profile.md section 2,
//! `[transcripts]`; data.md section 3, "The cost ledger"). Nothing here prices anything or
//! writes the store: [`find`] says which files hold one session, [`read`] what they say.
//!
//! The three formats, as their makers publish them:
//!
//! - Claude Code writes one JSON line per message to `<projects>/<folder>/<id>.jsonl`, and a
//!   subagent's lines to `<projects>/<folder>/<id>/subagents/*.jsonl`. A line of `type`
//!   `assistant` has `message.model` and `message.usage`, the Messages API's usage object
//!   (`input_tokens`, `output_tokens`, `cache_read_input_tokens`,
//!   `cache_creation_input_tokens`). One response can be written on several lines with the
//!   same `message.id`; the last one counts.
//! - Codex writes `<sessions>/YYYY/MM/DD/rollout-<time>-<id>.jsonl`. A `turn_context` line
//!   names the model; an `event_msg` of `payload.type` `token_count` carries
//!   `info.total_token_usage`, the session's running total (`input_tokens`,
//!   `cached_input_tokens` and `cache_write_input_tokens` of them, `output_tokens`), so herd
//!   counts what each one adds to the one before.
//! - Pi writes `<sessions>/<folder>/<time>_<id>.jsonl`. A `message` entry of role
//!   `assistant` has `model` and `usage` (`input`, `output`, `cacheRead`, `cacheWrite`); so
//!   do `usage` entries, and a `compaction` or `branch_summary` entry may have `usage` for
//!   the model in use. Every branch of the tree counts: each was paid for.
//!
//! Cursor writes no transcript herd can read tokens from, so its sessions are not counted:
//! its agent transcripts hold each message's role and text, with no model and no usage.
//!
//! The test fixtures are in the format of the version each harness's manifest tests, and are
//! named for it.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use herd_protocol::{parse_ms, Ms};
use serde::Serialize;
use serde_json::Value;

/// Tokens of the four kinds herd prices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tokens {
    /// Input read without the cache.
    pub(crate) input: u64,
    /// Output, reasoning included.
    pub(crate) output: u64,
    pub(crate) cache_read: u64,
    pub(crate) cache_write: u64,
}

impl Tokens {
    pub(crate) fn add(&mut self, o: Tokens) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
    }

    pub(crate) fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

/// One use of a model a transcript records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Usage {
    /// When, as the line says; `None` when it says nothing herd can read.
    pub(crate) at: Option<Ms>,
    pub(crate) model: String,
    pub(crate) tokens: Tokens,
}

/// The model name of a use whose model the transcript does not name.
pub(crate) const UNKNOWN_MODEL: &str = "unknown";

/// One file herd read, as it found it: an unchanged file is not read again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub(crate) struct Seen {
    /// Modified time, milliseconds.
    pub(crate) mtime: Ms,
    pub(crate) path: String,
    pub(crate) size: u64,
}

/// Why a session's transcript was not read in full.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    /// herd reads no transcript of this harness.
    Unsupported(String),
    /// `[transcripts]` names no folder for the harness.
    Off(String),
    /// No file was found.
    Missing(String),
    /// A file was found and could not be read.
    Unreadable(String),
}

impl Miss {
    pub(crate) fn status(&self) -> &'static str {
        match self {
            Miss::Unsupported(_) => "unsupported",
            Miss::Off(_) => "off",
            Miss::Missing(_) => "missing",
            Miss::Unreadable(_) => "unreadable",
        }
    }

    pub(crate) fn why(&self) -> &str {
        match self {
            Miss::Unsupported(w) | Miss::Off(w) | Miss::Missing(w) | Miss::Unreadable(w) => w,
        }
    }
}

/// Whether a harness session id can name a file: herd puts it in a path.
fn file_safe(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The folders right under `dir`, sorted; none when it cannot be listed.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// The files right under `dir` whose name `keep` accepts, sorted.
fn files_in(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| e.file_name().to_str().is_some_and(&keep))
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// What herd knows of a session to find its files.
pub(crate) struct Wanted<'a> {
    pub(crate) harness: &'a str,
    /// The harness's own id of the session.
    pub(crate) id: Option<&'a str>,
    /// The file the harness reported (Pi).
    pub(crate) path: Option<&'a str>,
    /// When herd made the session: Codex files sit in folders by date.
    pub(crate) created_at: Ms,
}

/// The files that hold one session under the folder `[transcripts]` names for its harness.
pub(crate) fn find(w: &Wanted<'_>, folder: Option<&str>) -> Result<Vec<PathBuf>, Miss> {
    let Some(folder) = folder else {
        return Err(Miss::Unsupported(format!(
            "herd reads no transcript of {}",
            w.harness
        )));
    };
    if folder.is_empty() {
        return Err(Miss::Off(format!("[transcripts].{} is not set", w.harness)));
    }
    let root = Path::new(folder);
    let Some(id) = w.id else {
        return Err(Miss::Missing(
            "herd has no harness session id for it".into(),
        ));
    };
    if !file_safe(id) {
        return Err(Miss::Unreadable(
            "its harness session id is not a file name".into(),
        ));
    }
    let found = match w.harness {
        "claude" => {
            let mut out = Vec::new();
            for d in subdirs(root) {
                let main = d.join(format!("{id}.jsonl"));
                if main.is_file() {
                    out.push(main);
                }
                out.extend(files_in(&d.join(id).join("subagents"), |n| {
                    n.ends_with(".jsonl")
                }));
            }
            out
        }
        "codex" => {
            // Folders by local date; look from the day before herd made the session on.
            let from = herd_protocol::format_ms(w.created_at - 86_400_000)[..10].replace('-', "");
            let tail = format!("-{id}.jsonl");
            let mut out = Vec::new();
            for y in subdirs(root) {
                for m in subdirs(&y) {
                    for d in subdirs(&m) {
                        let date: String = [&y, &m, &d]
                            .iter()
                            .filter_map(|p| p.file_name()?.to_str())
                            .collect();
                        if date.len() == 8 && date.as_str() < from.as_str() {
                            continue;
                        }
                        out.extend(files_in(&d, |n| {
                            n.starts_with("rollout-") && n.ends_with(&tail)
                        }));
                    }
                }
            }
            out
        }
        "pi" => {
            // The file the hook reported, when it lies under the folder; else by id.
            let root_real = std::fs::canonicalize(root).ok();
            let reported = w.path.and_then(|p| {
                let real = std::fs::canonicalize(p).ok()?;
                (real.starts_with(root_real.as_ref()?) && real.is_file()).then_some(real)
            });
            match reported {
                Some(p) => vec![p],
                None => {
                    let tail = format!("_{id}.jsonl");
                    subdirs(root)
                        .iter()
                        .flat_map(|d| files_in(d, |n| n.ends_with(&tail)))
                        .collect()
                }
            }
        }
        other => {
            return Err(Miss::Unsupported(format!(
                "herd reads no transcript of {other}"
            )))
        }
    };
    if found.is_empty() {
        return Err(Miss::Missing(format!(
            "no transcript of {id} under [transcripts].{}",
            w.harness
        )));
    }
    Ok(found)
}

/// The size and time of each file, as [`Seen`].
pub(crate) fn stat(files: &[PathBuf]) -> Result<Vec<Seen>, Miss> {
    files
        .iter()
        .map(|p| {
            let m = std::fs::metadata(p)
                .map_err(|e| Miss::Unreadable(format!("{}: {e}", p.display())))?;
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as Ms);
            Ok(Seen {
                mtime,
                path: p.to_string_lossy().into_owned(),
                size: m.len(),
            })
        })
        .collect()
}

/// What one harness's files say: every use of a model, in file order.
pub(crate) fn read(harness: &str, files: &[PathBuf]) -> Result<Vec<Usage>, Miss> {
    let mut out = Vec::new();
    for p in files {
        let f = File::open(p).map_err(|e| Miss::Unreadable(format!("{}: {e}", p.display())))?;
        let parsed = parse(harness, whole_lines(BufReader::new(f)));
        if parsed.lines > 0 && parsed.good == 0 {
            return Err(Miss::Unreadable(format!(
                "{}: no line of it reads as {harness}'s transcript",
                p.display()
            )));
        }
        out.extend(parsed.usages);
    }
    Ok(out)
}

/// The lines of one file, without the last one while its harness is still writing it: a last
/// line with no line end that is not a JSON object yet is left for the next read, so a file
/// caught mid-write is read as far as it is whole. A line that is not UTF-8 is kept as text
/// herd can't parse, and the lines after it are still read.
fn whole_lines(mut r: impl BufRead) -> impl Iterator<Item = String> {
    std::iter::from_fn(move || {
        let mut buf = Vec::new();
        match r.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => None,
            Ok(_) => {
                let ended = buf.last() == Some(&b'\n');
                let line = String::from_utf8_lossy(&buf)
                    .trim_end_matches(['\n', '\r'])
                    .to_string();
                let cut =
                    !ended && !serde_json::from_str::<Value>(&line).is_ok_and(|v| v.is_object());
                (!cut).then_some(line)
            }
        }
    })
}

/// What one file says, with how many of its lines herd could read.
#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub(crate) usages: Vec<Usage>,
    /// Lines that are not blank.
    pub(crate) lines: usize,
    /// Lines that are JSON objects.
    pub(crate) good: usize,
}

/// Reads the lines of one file of `harness`. A line that is not a JSON object is skipped
/// (the last one may be half written).
pub(crate) fn parse(harness: &str, lines: impl Iterator<Item = String>) -> Parsed {
    let mut out = Parsed::default();
    let objects = lines.filter(|l| !l.trim().is_empty()).filter_map(|l| {
        out.lines += 1;
        let v: Value = serde_json::from_str(&l).ok()?;
        v.is_object().then(|| {
            out.good += 1;
            v
        })
    });
    let usages = match harness {
        "claude" => claude(objects),
        "codex" => codex(objects),
        "pi" => pi(objects),
        _ => Vec::new(),
    };
    out.usages = usages;
    out
}

fn n(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn at(v: &Value) -> Option<Ms> {
    v.get("timestamp")
        .and_then(Value::as_str)
        .and_then(|s| parse_ms(s).ok())
}

fn claude(lines: impl Iterator<Item = Value>) -> Vec<Usage> {
    // By message id, in the order each first appears; the last line of an id counts.
    let mut order: Vec<String> = Vec::new();
    let mut by_id: BTreeMap<String, Usage> = BTreeMap::new();
    for (i, v) in lines.enumerate() {
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(m) = v.get("message") else { continue };
        let (Some(model), Some(u)) = (m.get("model").and_then(Value::as_str), m.get("usage"))
        else {
            continue;
        };
        if model == "<synthetic>" {
            continue;
        }
        let tokens = Tokens {
            input: n(u, "input_tokens"),
            output: n(u, "output_tokens"),
            cache_read: n(u, "cache_read_input_tokens"),
            cache_write: n(u, "cache_creation_input_tokens"),
        };
        let id = m
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("line {i}"));
        if !by_id.contains_key(&id) {
            order.push(id.clone());
        }
        by_id.insert(
            id,
            Usage {
                at: at(&v),
                model: model.to_string(),
                tokens,
            },
        );
    }
    order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .filter(|u| u.tokens.total() > 0)
        .collect()
}

fn codex(lines: impl Iterator<Item = Value>) -> Vec<Usage> {
    let mut out = Vec::new();
    let mut model: Option<String> = None;
    // The running total of the last `token_count`: input, cached, cache write, output.
    let mut before = [0u64; 4];
    for v in lines {
        let p = v.get("payload").unwrap_or(&Value::Null);
        match v.get("type").and_then(Value::as_str) {
            Some("turn_context") => {
                if let Some(m) = p.get("model").and_then(Value::as_str) {
                    model = Some(m.to_string());
                }
            }
            Some("event_msg") if p.get("type").and_then(Value::as_str) == Some("token_count") => {
                let Some(t) = p.get("info").and_then(|i| i.get("total_token_usage")) else {
                    continue;
                };
                let now = [
                    n(t, "input_tokens"),
                    n(t, "cached_input_tokens"),
                    n(t, "cache_write_input_tokens"),
                    n(t, "output_tokens"),
                ];
                // A total that went down started again (a new thread in the same file).
                let d: [u64; 4] = if now.iter().zip(&before).any(|(a, b)| a < b) {
                    now
                } else {
                    std::array::from_fn(|i| now[i] - before[i])
                };
                before = now;
                let tokens = Tokens {
                    input: d[0].saturating_sub(d[1] + d[2]),
                    output: d[3],
                    cache_read: d[1],
                    cache_write: d[2],
                };
                if tokens.total() > 0 {
                    out.push(Usage {
                        at: at(&v),
                        model: model.clone().unwrap_or_else(|| UNKNOWN_MODEL.into()),
                        tokens,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

fn pi(lines: impl Iterator<Item = Value>) -> Vec<Usage> {
    let mut out = Vec::new();
    // The model in use, for a summary's usage, which names none.
    let mut model: Option<String> = None;
    for v in lines {
        let (named, u) = match v.get("type").and_then(Value::as_str) {
            Some("message") => {
                let m = v.get("message").unwrap_or(&Value::Null);
                if m.get("role").and_then(Value::as_str) != Some("assistant") {
                    continue;
                }
                // The model of the conversation; a usage entry's is its own.
                if let Some(name) = m.get("model").and_then(Value::as_str) {
                    model = Some(name.to_string());
                }
                (m.get("model"), m.get("usage"))
            }
            Some("usage") => (v.get("model"), v.get("usage")),
            Some("model_change") => {
                if let Some(m) = v.get("modelId").and_then(Value::as_str) {
                    model = Some(m.to_string());
                }
                continue;
            }
            Some("compaction" | "branch_summary") => (None, v.get("usage")),
            _ => continue,
        };
        let Some(u) = u.filter(|u| u.is_object()) else {
            continue;
        };
        let tokens = Tokens {
            input: n(u, "input"),
            output: n(u, "output"),
            cache_read: n(u, "cacheRead"),
            cache_write: n(u, "cacheWrite"),
        };
        if tokens.total() > 0 {
            out.push(Usage {
                at: at(&v),
                model: named
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| model.clone())
                    .unwrap_or_else(|| UNKNOWN_MODEL.into()),
                tokens,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each fixture is in the format of the harness version in its name: the version its
    // built-in manifest names as tested ([`the_fixtures_are_of_the_tested_versions`]).
    const CLAUDE: &str = include_str!("../tests/fixtures/transcripts/claude-2.1.351.jsonl");
    const CLAUDE_AGENT: &str =
        include_str!("../tests/fixtures/transcripts/claude-2.1.351-subagent.jsonl");
    const CODEX: &str = include_str!("../tests/fixtures/transcripts/codex-0.154.0.jsonl");
    const PI: &str = include_str!("../tests/fixtures/transcripts/pi-1.6.1.jsonl");

    /// The folder of the fixtures.
    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/transcripts")
    }

    /// A transcript format changes with the harness's version. Each harness herd reads has
    /// fixtures named for the version its built-in manifest tests, and no other, so moving a
    /// manifest to a new version fails here until its transcripts are captured again.
    #[test]
    fn the_fixtures_are_of_the_tested_versions() {
        let names: Vec<String> = std::fs::read_dir(fixtures())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        for harness in ["claude", "codex", "pi"] {
            let text = herd_profile::harness::builtin_text(harness).unwrap();
            let m = herd_profile::harness::Manifest::parse(harness, text).unwrap();
            let tested = m.probe.tested.trim_start_matches('=');
            let mine: Vec<&String> = names
                .iter()
                .filter(|n| n.starts_with(&format!("{harness}-")))
                .collect();
            assert!(!mine.is_empty(), "no fixture of {harness}");
            for n in mine {
                assert!(
                    n.starts_with(&format!("{harness}-{tested}."))
                        || n.starts_with(&format!("{harness}-{tested}-")),
                    "{n} is not of {harness} {tested}, the version its manifest tests"
                );
            }
        }
        // Claude Code and Codex write their version into the file too.
        assert!(CLAUDE.lines().all(|l| l.contains(r#""version":"2.1.351""#)));
        assert!(CODEX.contains(r#""cli_version":"0.154.0""#));
    }

    fn lines(s: &str) -> impl Iterator<Item = String> + '_ {
        s.lines().map(str::to_string)
    }

    /// Tokens per model over every use.
    fn per_model(u: &[Usage]) -> BTreeMap<String, Tokens> {
        let mut out: BTreeMap<String, Tokens> = BTreeMap::new();
        for x in u {
            out.entry(x.model.clone()).or_default().add(x.tokens);
        }
        out
    }

    fn t(input: u64, output: u64, cache_read: u64, cache_write: u64) -> Tokens {
        Tokens {
            input,
            output,
            cache_read,
            cache_write,
        }
    }

    #[test]
    fn claude_counts_each_response_once_by_its_message_id() {
        // msg_a is written on two lines with the same usage, msg_b on two lines where the
        // last one counts; the synthetic line, the user line and the half-written last line
        // count for nothing.
        let p = parse("claude", lines(CLAUDE));
        let m = per_model(&p.usages);
        assert_eq!(
            m,
            BTreeMap::from([
                ("example-large".to_string(), t(30, 1200, 50_000, 4000)),
                ("example-small".to_string(), t(5, 40, 0, 900)),
            ])
        );
        assert_eq!(p.usages.len(), 3);
        // A response's time is its last line's.
        assert_eq!(
            p.usages[0].at,
            Some(parse_ms("2026-12-20T09:00:02.000Z").unwrap())
        );
        assert_eq!(p.lines, 8);
        assert_eq!(p.good, 7);
    }

    #[test]
    fn a_claude_subagent_file_counts_on_its_own() {
        let m = per_model(&parse("claude", lines(CLAUDE_AGENT)).usages);
        assert_eq!(
            m,
            BTreeMap::from([("example-small".to_string(), t(7, 60, 1000, 0))])
        );
    }

    #[test]
    fn codex_counts_what_each_running_total_adds() {
        // Two totals, the second the first plus one turn; a token_count without info adds
        // nothing; the model changes between the two turns.
        let m = per_model(&parse("codex", lines(CODEX)).usages);
        assert_eq!(
            m,
            BTreeMap::from([
                ("example-codex".to_string(), t(800, 300, 1200, 0)),
                ("example-codex-mini".to_string(), t(100, 50, 2000, 100)),
            ])
        );
    }

    #[test]
    fn pi_counts_assistant_messages_usage_entries_and_summaries() {
        let m = per_model(&parse("pi", lines(PI)).usages);
        assert_eq!(
            m,
            BTreeMap::from([
                ("example-large".to_string(), t(120, 500, 3000, 200)),
                ("example-pi".to_string(), t(1010, 210, 5000, 0)),
            ])
        );
    }

    #[test]
    fn a_file_with_no_readable_line_is_unreadable_not_zero() {
        let dir = std::env::temp_dir().join(format!("herd-transcript-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.jsonl");
        std::fs::write(&bad, "not json\nnor this\n").unwrap();
        let empty = dir.join("empty.jsonl");
        std::fs::write(&empty, "").unwrap();
        assert!(matches!(read("claude", &[bad]), Err(Miss::Unreadable(_))));
        // An empty file is a session that wrote nothing yet: no use, and no error.
        assert_eq!(read("claude", &[empty]).unwrap(), Vec::new());
        assert!(matches!(
            read("claude", &[dir.join("gone.jsonl")]),
            Err(Miss::Unreadable(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_read_while_its_last_line_is_written_is_read_as_far_as_it_is_whole() {
        let dir = std::env::temp_dir().join(format!("herd-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let whole: Vec<&str> = CLAUDE
            .lines()
            .filter(|l| l.contains("\"usage\"") && !l.contains("<synthetic>"))
            .collect();
        let first = whole[0];
        let usage = |text: &str| {
            let f = dir.join("s.jsonl");
            std::fs::write(&f, text).unwrap();
            read("claude", &[f])
        };
        // Caught while the first line was half written: nothing yet, and no error.
        assert_eq!(usage(&first[..first.len() / 2]).unwrap(), Vec::new());
        // Whole lines before a cut-off one: the whole ones count, the cut one waits.
        let one = usage(&format!("{first}\n")).unwrap();
        assert_eq!(one.len(), 1);
        let cut = usage(&format!("{first}\n{}", &whole[2][..40])).unwrap();
        assert_eq!(cut, one);
        // A last line with no line end that is whole JSON counts.
        assert_eq!(usage(first).unwrap(), one);
        // A file of nothing but lines that aren't JSON is still unreadable.
        assert!(matches!(usage("not json\nnor"), Err(Miss::Unreadable(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn find_looks_where_each_harness_writes() {
        let root = std::env::temp_dir().join(format!("herd-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let claude = root.join("claude");
        std::fs::create_dir_all(claude.join("-work-a/s1/subagents")).unwrap();
        std::fs::write(claude.join("-work-a/s1.jsonl"), CLAUDE).unwrap();
        std::fs::write(
            claude.join("-work-a/s1/subagents/agent-x.jsonl"),
            CLAUDE_AGENT,
        )
        .unwrap();
        let codex = root.join("codex");
        std::fs::create_dir_all(codex.join("2026/12/20")).unwrap();
        std::fs::write(
            codex.join("2026/12/20/rollout-2026-12-20T09-00-00-c1.jsonl"),
            CODEX,
        )
        .unwrap();
        let pi = root.join("pi");
        std::fs::create_dir_all(pi.join("--work-a--")).unwrap();
        std::fs::write(pi.join("--work-a--/2026-12-20T09-00-00_p1.jsonl"), PI).unwrap();
        let s = |dir: &Path| dir.to_string_lossy().into_owned();
        let w = |harness, id| Wanted {
            harness,
            id: Some(id),
            path: None,
            created_at: parse_ms("2026-12-20T08:00:00.000Z").unwrap(),
        };
        assert_eq!(
            find(&w("claude", "s1"), Some(&s(&claude))).unwrap().len(),
            2
        );
        assert_eq!(find(&w("codex", "c1"), Some(&s(&codex))).unwrap().len(), 1);
        assert_eq!(find(&w("pi", "p1"), Some(&s(&pi))).unwrap().len(), 1);
        // A session made a few days after the file's date is not looked for there.
        let later = Wanted {
            created_at: parse_ms("2026-12-23T08:00:00.000Z").unwrap(),
            ..w("codex", "c1")
        };
        assert!(matches!(
            find(&later, Some(&s(&codex))),
            Err(Miss::Missing(_))
        ));
        assert!(matches!(
            find(&w("claude", "s2"), Some(&s(&claude))),
            Err(Miss::Missing(_))
        ));
        assert!(matches!(
            find(&w("claude", "s1"), Some("")),
            Err(Miss::Off(_))
        ));
        assert!(matches!(
            find(&w("cursor", "x"), None),
            Err(Miss::Unsupported(_))
        ));
        assert!(matches!(
            find(&w("claude", "../s1"), Some(&s(&claude))),
            Err(Miss::Unreadable(_))
        ));
        // A Pi path the hook reported is read only when it lies under the folder.
        let outside = root.join("elsewhere.jsonl");
        std::fs::write(&outside, PI).unwrap();
        let reported = Wanted {
            path: Some(outside.to_str().unwrap()),
            ..w("pi", "p9")
        };
        assert!(matches!(
            find(&reported, Some(&s(&pi))),
            Err(Miss::Missing(_))
        ));
        let inside = pi.join("--work-a--/2026-12-20T09-00-00_p1.jsonl");
        let reported = Wanted {
            path: Some(inside.to_str().unwrap()),
            ..w("pi", "p9")
        };
        assert_eq!(find(&reported, Some(&s(&pi))).unwrap().len(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

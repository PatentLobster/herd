//! Live harness sessions and their recent transcript lines. A harness is a
//! data table in the config; nothing here names a product.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::time::SystemTime;

use ruzstd::decoding::{FrameDecoder, StreamingDecoder};
use serde_json::Value;

use crate::config::Config;
use crate::glob;
use crate::inuse::{procs, Session};
use crate::state::epoch;

const MAX_FILES: usize = 20_000;

/// Days since 1970-01-01 for a civil date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse `YYYY-MM-DDTHH:MM:SS[.fff][Z|+HH:MM|-HH:MM]` as epoch seconds. No zone means UTC,
/// which is what the harnesses write (v1 was off by an hour under daylight saving).
pub fn parse_time(ts: &str) -> Option<i64> {
    let b = ts.as_bytes();
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || (b[10] != b'T' && b[10] != b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |r: std::ops::Range<usize>| ts.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, s) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let mut t = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s;
    let mut rest = &ts[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        rest = frac.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let rb = rest.as_bytes();
    if rb.len() >= 6 && (rb[0] == b'+' || rb[0] == b'-') && rb[3] == b':' {
        let oh = rest.get(1..3)?.parse::<i64>().ok()?;
        let om = rest.get(4..6)?.parse::<i64>().ok()?;
        let off = oh * 3600 + om * 60;
        t -= if rb[0] == b'+' { off } else { -off };
    }
    Some(t)
}

/// The time of a transcript line, from its `"timestamp": "..."` field.
fn line_time(line: &str) -> Option<i64> {
    let at = line.find("\"timestamp\"")?;
    let rest = line[at + "\"timestamp\"".len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start().strip_prefix('"')?;
    parse_time(rest.get(..rest.find('"')?)?)
}

/// Reads every frame of a zstd file one after the other.
struct ZstdFrames {
    inner: Option<StreamingDecoder<BufReader<File>, FrameDecoder>>,
}

impl Read for ZstdFrames {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let Some(dec) = self.inner.as_mut() else {
                return Ok(0);
            };
            let n = dec.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            let Some(dec) = self.inner.take() else {
                return Ok(0);
            };
            let mut src = dec.into_inner();
            if src.fill_buf()?.is_empty() {
                return Ok(0);
            }
            match StreamingDecoder::new(src) {
                Ok(d) => self.inner = Some(d),
                Err(_) => return Ok(0),
            }
        }
    }
}

fn open_lines(path: &Path) -> Option<Box<dyn BufRead>> {
    let file = File::open(path).ok()?;
    let name = path.file_name()?.to_string_lossy().into_owned();
    if name.ends_with(".zst") {
        let dec = StreamingDecoder::new(BufReader::new(file)).ok()?;
        Some(Box::new(BufReader::new(ZstdFrames { inner: Some(dec) })))
    } else {
        Some(Box::new(BufReader::new(file)))
    }
}

/// Transcript lines newer than `since` (epoch seconds), lower-cased. Lines without a timestamp
/// count. With `own_line`, only lines that contain that marker are kept: the agent's own
/// messages and tool calls, not tool output such as a listing that names every worktree.
/// None when the file cannot be opened or decoded.
pub fn recent_text(path: &Path, since: i64, own_line: Option<&str>) -> Option<String> {
    let reader = open_lines(path)?;
    let spaced = own_line.map(|m| m.replace("\":\"", "\": \""));
    let mut out = String::new();
    for raw in reader.split(b'\n') {
        let Ok(raw) = raw else {
            break; // a file that is still being written may end in a partial frame
        };
        let line = String::from_utf8_lossy(&raw);
        if let (Some(marker), Some(spaced)) = (own_line, spaced.as_deref()) {
            if !line.contains(marker) && !line.contains(spaced) {
                continue;
            }
        }
        if let Some(t) = line_time(&line) {
            if t < since {
                continue;
            }
        }
        out.push_str(&line.to_lowercase());
        out.push('\n');
    }
    Some(out)
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !id.contains("..")
}

fn stem(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = name.strip_suffix(".zst").unwrap_or(&name);
    name.strip_suffix(".jsonl").unwrap_or(name).to_string()
}

fn tail(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    chars[chars.len().saturating_sub(n)..].iter().collect()
}

/// The session file outlived its process (a crash, a reboot) and its pid now belongs to a
/// process that started at another time: the file's `procStart` (`ps -o lstart` text in UTC)
/// is not that process's start, or the process started well after the file's `startedAt`
/// (epoch ms). When neither can be compared, the session counts as live.
fn pid_reused(v: &Value, pid: i32) -> bool {
    let recorded = v
        .get("procStart")
        .and_then(Value::as_str)
        .and_then(procs::parse_lstart);
    let started_at = v
        .get("startedAt")
        .and_then(Value::as_i64)
        .map(|ms| ms / 1000);
    if recorded.is_none() && started_at.is_none() {
        return false;
    }
    let Some(actual) = procs::start_epoch(pid) else {
        return false;
    };
    if let Some(r) = recorded {
        return (actual - r).abs() > 2;
    }
    // The session is written after its process starts, never before.
    started_at.is_some_and(|s| actual > s + 120)
}

/// Every live session of every enabled harness, other than the caller's own.
pub fn scan(
    cfg: &Config,
    comms: &HashSet<String>,
    me: &HashSet<i32>,
    now: SystemTime,
    unknown: &mut Vec<String>,
) -> Vec<Session> {
    let since = epoch(now) - (cfg.recent_hours * 3600.0) as i64;
    let mut found = Vec::new();
    let mut unreadable = false;
    for (name, h) in &cfg.harness {
        let (true, Some(dir)) = (h.enabled, h.state_dir.as_deref()) else {
            continue;
        };
        let pattern = |rel: &str| format!("{}/{}", dir.display(), rel);
        if let Some(live) = &h.live_sessions {
            for file in glob::expand(&pattern(live), MAX_FILES) {
                let Some(v) = std::fs::read_to_string(&file)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                else {
                    continue;
                };
                let (Some(pid), Some(sid)) = (
                    v.get("pid").and_then(Value::as_i64),
                    v.get("sessionId").and_then(Value::as_str),
                ) else {
                    continue;
                };
                let pid = pid as i32;
                if me.contains(&pid) || !procs::alive(pid) || pid_reused(&v, pid) {
                    continue;
                }
                let short: String = sid.chars().take(8).collect();
                let label = format!(
                    "{name}:{}",
                    v.get("name")
                        .and_then(Value::as_str)
                        .filter(|n| !n.is_empty())
                        .unwrap_or(&short)
                );
                let mut text = String::new();
                if let (Some(tr), true) = (&h.transcripts, safe_id(sid)) {
                    for t in glob::expand(&pattern(&tr.replace("{session_id}", sid)), MAX_FILES) {
                        match recent_text(&t, since, h.own_line.as_deref()) {
                            Some(s) => text.push_str(&s),
                            None => unreadable = true,
                        }
                    }
                }
                found.push(Session {
                    label,
                    pid: Some(pid),
                    cwd: v.get("cwd").and_then(Value::as_str).map(String::from),
                    sid: Some(sid.to_string()),
                    text,
                });
            }
        } else if let Some(tr) = &h.transcripts {
            if !h.process_names.iter().any(|n| comms.contains(n)) {
                continue;
            }
            for t in glob::expand(&pattern(tr), MAX_FILES) {
                let fresh = std::fs::metadata(&t)
                    .and_then(|m| m.modified())
                    .map(|m| epoch(m) >= since)
                    .unwrap_or(true);
                if !fresh {
                    continue;
                }
                match recent_text(&t, since, h.own_line.as_deref()) {
                    Some(text) => found.push(Session {
                        label: format!("{name}:{}", tail(&stem(&t), 8)),
                        pid: None,
                        cwd: None,
                        sid: None,
                        text,
                    }),
                    None => unreadable = true,
                }
            }
        }
    }
    if unreadable {
        unknown.push("transcripts".to_string());
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_parsing() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-01-02T03:04:05.678Z"), Some(1_767_323_045));
        assert_eq!(parse_time("2026-01-02T03:04:05"), Some(1_767_323_045));
        assert_eq!(parse_time("2026-01-02T05:04:05+02:00"), Some(1_767_323_045));
        assert_eq!(
            parse_time("2026-01-01T22:04:05.1-05:00"),
            Some(1_767_323_045)
        );
        assert_eq!(parse_time("2024-02-29T12:00:00Z"), Some(1_709_208_000));
        assert_eq!(parse_time("not a time"), None);
        assert_eq!(parse_time("2026-13-02T03:04:05Z"), None);
    }

    #[test]
    fn a_summer_timestamp_is_not_shifted_by_an_hour() {
        // v1 subtracted the winter offset from a local-time conversion; UTC needs no offset.
        assert_eq!(parse_time("2026-07-01T12:00:00Z"), Some(1_782_907_200));
    }

    #[test]
    fn line_time_finds_the_field() {
        assert_eq!(
            line_time(r#"{"type":"assistant","timestamp":"1970-01-01T00:01:00.000Z"}"#),
            Some(60)
        );
        assert_eq!(
            line_time(r#"{"timestamp": "1970-01-01T00:01:00Z","x":1}"#),
            Some(60)
        );
        assert_eq!(line_time(r#"{"no":"time"}"#), None);
    }

    fn write_lines(path: &Path, lines: &[&str], zstd: bool) {
        let text = lines.join("\n") + "\n";
        if zstd {
            let data = ruzstd::encoding::compress_to_vec(
                text.as_bytes(),
                ruzstd::encoding::CompressionLevel::Fastest,
            );
            std::fs::write(path, data).unwrap();
        } else {
            std::fs::write(path, text).unwrap();
        }
    }

    const OLD: &str =
        r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00Z","text":"cd /W/OLD"}"#;
    const NEW: &str =
        r#"{"type":"assistant","timestamp":"2026-01-03T00:00:00Z","text":"cd /W/NEW"}"#;
    const TOOL: &str =
        r#"{"type":"user","timestamp":"2026-01-03T00:00:01Z","text":"/w/tool-output"}"#;
    const BARE: &str = r#"{"type": "assistant","text":"/w/no-time"}"#;

    #[test]
    fn recent_text_filters_by_time_and_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("s.jsonl");
        write_lines(&f, &[OLD, NEW, TOOL, BARE], false);
        let since = parse_time("2026-01-02T00:00:00Z").unwrap();
        let own = recent_text(&f, since, Some("\"type\":\"assistant\"")).unwrap();
        assert!(
            own.contains("/w/new") && own.contains("/w/no-time"),
            "{own}"
        );
        assert!(
            !own.contains("/w/old") && !own.contains("/w/tool-output"),
            "{own}"
        );
        let all = recent_text(&f, since, None).unwrap();
        assert!(all.contains("/w/tool-output") && !all.contains("/w/old"));
        assert!(recent_text(&tmp.path().join("missing.jsonl"), since, None).is_none());
    }

    #[test]
    fn compressed_transcripts_are_read() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("rollout-abc.jsonl.zst");
        write_lines(&f, &[OLD, NEW], true);
        // a second frame appended to the same file
        let more = ruzstd::encoding::compress_to_vec(
            format!("{BARE}\n").as_bytes(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        let mut data = std::fs::read(&f).unwrap();
        data.extend_from_slice(&more);
        std::fs::write(&f, data).unwrap();
        let since = parse_time("2026-01-02T00:00:00Z").unwrap();
        let text = recent_text(&f, since, None).unwrap();
        assert!(
            text.contains("/w/new") && text.contains("/w/no-time") && !text.contains("/w/old"),
            "{text}"
        );
        assert_eq!(stem(&f), "rollout-abc");
        // not zstd at all
        let bad = tmp.path().join("bad.jsonl.zst");
        std::fs::write(&bad, "plain text").unwrap();
        assert!(recent_text(&bad, since, None).is_none());
    }

    #[test]
    fn ids_and_tails() {
        assert!(safe_id("0f0f-11_aa.b"));
        assert!(!safe_id("../x") && !safe_id("a/b") && !safe_id("*") && !safe_id(""));
        assert_eq!(tail("rollout-2026-abcdefgh", 8), "abcdefgh");
        assert_eq!(tail("abc", 8), "abc");
    }
}

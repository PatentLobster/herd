//! `rescues.list` (wire.md section 7, "Reads for the board"): the rescues herd keeps of the
//! worktrees it removed (profile.md section 3, "Rescues"), read from their folders.
//!
//! herd-exec's `rescue` module makes them: a folder `state/rescue/<made_at>-<session>/` with
//! `rescue.json`, `files/` and `left-out.txt`, and a ref in the repository. This reads only
//! `rescue.json` of each folder; a folder without a readable one is left out, as the prune
//! leaves it alone.

use std::path::Path;

use herd_protocol::time::format_ms;
use serde_json::{json, Value};

use crate::state::Shared;

/// One rescue as the board lists it, from its folder and its `rescue.json`; None when the
/// record has no `made_at`. `days`: how long herd keeps one, for `expires_at`.
pub(crate) fn entry(dir: &Path, record: &Value, days: Option<u32>) -> Option<Value> {
    let made = record["made_at"].as_i64()?;
    let s = |k: &str| record[k].as_str().map(str::to_string);
    Some(json!({
        "dir": dir.to_string_lossy(),
        "made_at": format_ms(made),
        "expires_at": days.map(|d| format_ms(made + i64::from(d) * 86_400_000)),
        "session": s("session"),
        "item": s("item"),
        "worktree": s("worktree"),
        "git_dir": s("git_dir"),
        "ref": s("ref"),
        "head": s("head"),
        "copied": record["copied"].as_u64().unwrap_or(0),
        "left_out": record["left_out"].as_u64().unwrap_or(0),
    }))
}

/// Every rescue under `root`, newest first.
pub(crate) fn list(root: &Path, days: Option<u32>) -> Vec<Value> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<(i64, Value)> = Vec::new();
    for e in rd.flatten() {
        let dir = e.path();
        let Ok(text) = std::fs::read_to_string(dir.join("rescue.json")) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Some(row) = entry(&dir, &v, days) {
            out.push((v["made_at"].as_i64().unwrap_or(0), row));
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.0));
    out.into_iter().map(|(_, v)| v).collect()
}

/// The answer: the folder of every rescue, how many days herd keeps one (the approved
/// `[cleanup] rescue_days`, else the compiled 30), and the rescues.
pub(crate) fn answer(shared: &Shared) -> Value {
    let root = shared.home.state_dir().join("rescue");
    let profile = shared.profile();
    let days = profile
        .policy
        .as_ref()
        .filter(|_| profile.acked)
        .and_then(|p| p.cleanup.map(|c| c.rescue_days))
        .unwrap_or(30);
    json!({
        "root": root.to_string_lossy(),
        "days": days,
        "rescues": list(&root, Some(days)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_says_when_the_rescue_goes() {
        let rec = json!({"made_at": 0, "session": "s_1", "item": "demo/1", "worktree": "/w",
            "git_dir": "/r/.git", "ref": "refs/herd/rescue/demo/1/abc", "head": "abc",
            "copied": 2, "left_out": 1});
        let e = entry(Path::new("/h/state/rescue/0-s_1"), &rec, Some(30)).unwrap();
        assert_eq!(e["made_at"], "1970-01-01T00:00:00.000Z");
        assert_eq!(e["expires_at"], "1970-01-31T00:00:00.000Z");
        assert_eq!(e["item"], "demo/1");
        assert_eq!(e["copied"], 2);
        assert!(entry(Path::new("/x"), &json!({"session": "s_1"}), Some(30)).is_none());
        assert_eq!(
            entry(Path::new("/x"), &json!({"made_at": 5}), None).unwrap()["expires_at"],
            Value::Null
        );
    }
}

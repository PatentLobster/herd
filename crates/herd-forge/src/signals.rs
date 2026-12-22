//! Which incidents a PR snapshot holds open (data.md section 6). An incident is
//! (`kind`, `subject`, `head`) and opens at most once ever, so each episode is tied to the
//! head commit: a new push is a new episode. herdd opens every episode this returns (the
//! store's S10 keeps it once) and closes the open `pr.*` incidents of the subject that are
//! not returned any more. `pr.merged` and `pr.closed` close at once.

use herd_protocol::{parse_ms, IncidentKind, Ms};
use serde_json::Value;

/// The incident kinds a PR snapshot holds open while it lasts.
pub const PR_KINDS: [IncidentKind; 5] = [
    IncidentKind::PrCiFailed,
    IncidentKind::PrConflict,
    IncidentKind::PrBehind,
    IncidentKind::PrThreads,
    IncidentKind::PrChangesRequested,
];

/// One episode a snapshot holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Episode {
    /// The signal.
    pub kind: IncidentKind,
    /// The episode marker: the head commit; `<head>:<newest comment>` for `pr.threads`; the
    /// merge commit for `pr.merged`.
    pub head: String,
}

/// The episodes of one snapshot at `now`.
///
/// - `quiet_ms`: `review.comments_quiet_min`; `pr.threads` opens only once the newest
///   counted comment is that old, so a reviewer who writes several comments gets one nudge.
/// - `cascade`: another item's PR merged into this PR's base; only then is `behind` a
///   signal (the rebase cascade), since a branch is behind its base most of the time.
pub fn episodes(snap: &Value, now: Ms, quiet_ms: i64, cascade: bool) -> Vec<Episode> {
    let head = snap["head"].as_str().unwrap_or_default().to_string();
    let ep = |kind, head: String| Episode { kind, head };
    match snap["state"].as_str() {
        Some("merged") => {
            let sha = snap["merged_sha"].as_str().unwrap_or(&head).to_string();
            return vec![ep(IncidentKind::PrMerged, sha)];
        }
        Some("closed") => return vec![ep(IncidentKind::PrClosed, head)],
        _ => {}
    }
    let mut out = Vec::new();
    if snap["checks"]["state"] == "failure" {
        out.push(ep(IncidentKind::PrCiFailed, head.clone()));
    }
    if snap["mergeable"] == "conflict" {
        out.push(ep(IncidentKind::PrConflict, head.clone()));
    }
    if snap["behind"] == true && cascade {
        out.push(ep(IncidentKind::PrBehind, head.clone()));
    }
    let t = &snap["threads"];
    let counted = t["counted"].as_array().is_some_and(|a| !a.is_empty());
    if counted {
        if let (Some(newest), Some(at)) = (t["newest"].as_str(), t["newest_at"].as_str()) {
            let at = parse_ms(at).unwrap_or(now);
            if now - at >= quiet_ms {
                out.push(ep(IncidentKind::PrThreads, format!("{head}:{newest}")));
            }
        }
    }
    if snap["review"] == "changes_requested" {
        out.push(ep(IncidentKind::PrChangesRequested, head));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snap() -> Value {
        json!({"state": "open", "head": "aaa1111", "checks": {"state": "failure", "failed": ["build"]},
               "mergeable": "conflict", "behind": true, "review": "changes_requested",
               "threads": {"unresolved": 1, "counted": ["T_1"], "newest": "C_9",
                           "newest_at": "2026-11-27T10:00:00.000Z"}, "merged_sha": null})
    }

    fn at(t: &str) -> Ms {
        parse_ms(t).unwrap()
    }

    #[test]
    fn each_signal_is_an_episode_of_the_head_commit() {
        let now = at("2026-11-27T10:10:00.000Z");
        let eps = episodes(&snap(), now, 5 * 60_000, true);
        let kinds: Vec<_> = eps.iter().map(|e| (e.kind, e.head.as_str())).collect();
        assert_eq!(
            kinds,
            vec![
                (IncidentKind::PrCiFailed, "aaa1111"),
                (IncidentKind::PrConflict, "aaa1111"),
                (IncidentKind::PrBehind, "aaa1111"),
                (IncidentKind::PrThreads, "aaa1111:C_9"),
                (IncidentKind::PrChangesRequested, "aaa1111"),
            ]
        );
    }

    #[test]
    fn threads_wait_for_quiet_and_behind_waits_for_a_merge() {
        let early = at("2026-11-27T10:03:00.000Z");
        let eps = episodes(&snap(), early, 5 * 60_000, false);
        assert!(!eps.iter().any(|e| e.kind == IncidentKind::PrThreads));
        assert!(!eps.iter().any(|e| e.kind == IncidentKind::PrBehind));
        let mut s = snap();
        s["threads"] = json!({"unresolved": 2});
        let eps = episodes(&s, at("2026-11-28T00:00:00.000Z"), 0, false);
        assert!(
            !eps.iter().any(|e| e.kind == IncidentKind::PrThreads),
            "a brief read counts nothing"
        );
    }

    #[test]
    fn merged_and_closed_are_one_episode_each() {
        let mut s = snap();
        s["state"] = json!("merged");
        s["merged_sha"] = json!("bbb2222");
        assert_eq!(
            episodes(&s, 0, 0, true),
            vec![Episode {
                kind: IncidentKind::PrMerged,
                head: "bbb2222".into()
            }]
        );
        s["state"] = json!("closed");
        assert_eq!(
            episodes(&s, 0, 0, true),
            vec![Episode {
                kind: IncidentKind::PrClosed,
                head: "aaa1111".into()
            }]
        );
    }
}

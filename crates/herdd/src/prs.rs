//! `prs.list` (api 0 addition, the board's PRs screen): the owner's open PRs as the forge last
//! read them, each with the item and the live session herd started that hold it, the forge
//! commands waiting for it, and what it needs; and the PRs merged in the last seven days.
//! Built from the `forge` facts only: it never asks the forge. The web app only, like the
//! Library: it names repositories, branches and people.

use std::sync::Arc;

use herd_forge::PrRef;
use herd_protocol::{
    format_ms, parse_ms, CommandKind, CommandStatus, ErrorBody, ErrorCode, FactSource, ItemState,
    SessionState,
};
use herd_store::model::{CommandFilter, Item, SessionFilter};
use serde_json::{json, Value};

use crate::state::Shared;
use crate::wire::store_error;

/// Merged PRs younger than this are listed.
const MERGED_DAYS: i64 = 7;

/// The kinds a PR row shows while they wait.
const PR_KINDS: [CommandKind; 4] = [
    CommandKind::NudgeCi,
    CommandKind::NudgeConflict,
    CommandKind::NudgeComments,
    CommandKind::PrSessionStart,
];

/// What a PR needs, v1's grouping: `ready` (its item is ready, or approved with green checks
/// and no conflict), `action` (failing checks, threads that count or unresolved ones,
/// changes requested, a conflict), `draft`, else `review`.
pub(crate) fn need(snap: &Value, item: Option<&Item>) -> &'static str {
    let draft = snap["draft"] == true;
    let checks = snap["checks"]["state"].as_str().unwrap_or("none");
    let conflict = snap["mergeable"] == "conflict";
    let t = &snap["threads"];
    let threads = match t["counted"].as_array() {
        Some(c) => c.len(),
        None => t["unresolved"].as_u64().unwrap_or(0) as usize,
    };
    if item.is_some_and(|i| i.state == ItemState::Ready) {
        return "ready";
    }
    // The review queue of `[backpressure]` counts the same pull requests.
    if herd_store::model::pr_ready_to_merge(snap) {
        return "ready";
    }
    if checks == "failure"
        || threads > 0
        || snap["review"] == "changes_requested"
        || (!draft && conflict)
    {
        return "action";
    }
    if draft {
        "draft"
    } else {
        "review"
    }
}

/// The ticket in the PR's title, else its branch, by `[tickets].pattern`, in upper case.
fn ticket(re: Option<&regex::Regex>, snap: &Value) -> Option<String> {
    let re = re?;
    for k in ["title", "branch"] {
        if let Some(m) = snap[k].as_str().and_then(|s| re.find(s)) {
            return Some(m.as_str().to_uppercase());
        }
    }
    None
}

pub(crate) async fn list(shared: &Arc<Shared>, web: bool) -> Result<Value, ErrorBody> {
    if !web {
        return Err(ErrorBody::new(
            ErrorCode::BadRequest,
            "prs.list is served to the web app only",
        ));
    }
    let (forge, forge_why) = crate::forge::text(shared);
    let profile = shared.profile();
    let p = profile.profile.clone();
    let host = p.as_ref().map(|p| p.forge.host.clone()).unwrap_or_default();
    let account = p
        .as_ref()
        .map(|p| p.forge.account.clone())
        .unwrap_or_default();
    let owners: Vec<String> = p
        .as_ref()
        .map(|p| p.forge.owners.clone())
        .unwrap_or_default();
    let re = p
        .as_ref()
        .filter(|p| p.tickets.kind == "pattern" && !p.tickets.pattern.is_empty())
        .and_then(|p| {
            regex::RegexBuilder::new(&p.tickets.pattern)
                .case_insensitive(true)
                .build()
                .ok()
        });
    let now = shared.now();
    let host_ok = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    let host2 = host.clone();
    let r = shared
        .store
        .read(move |v| {
            let host = host2;
            let mut open = Vec::new();
            let mut merged = Vec::new();
            let mut fetched: Option<i64> = None;
            for f in v.facts(FactSource::Forge)? {
                let Some(pr) = PrRef::from_subject(&f.subject) else { continue };
                if !owners.iter().any(|o| o == &pr.owner) {
                    continue;
                }
                let snap = f.snapshot.to_value();
                let mut items = v.items_by_pr(&pr.repo(), pr.number)?;
                items.sort_by_key(|i| (matches!(i.state, ItemState::Done | ItemState::Closed), i.plan_id == "adhoc", i.created_at));
                let item = items.first().cloned();
                let mine = snap["author"].as_str().is_some_and(|a| a.eq_ignore_ascii_case(&account));
                if !mine && item.is_none() {
                    continue;
                }
                fetched = Some(fetched.map_or(f.fetched_at, |x: i64| x.max(f.fetched_at)));
                let state = snap["state"].as_str().unwrap_or("open").to_string();
                let session = match &item {
                    Some(i) => v
                        .sessions(&SessionFilter {
                            item: Some(i.id.clone()),
                            states: vec![SessionState::Starting, SessionState::Live],
                            ..SessionFilter::default()
                        })?
                        .into_iter()
                        .find(|s| matches!(s.role.as_deref(), Some("worker" | "reviewer")))
                        .map(|s| json!({"id": s.id, "name": s.name, "role": s.role, "harness": s.harness,
                                        "state": s.state.as_str(), "status": s.status.as_str()})),
                    None => None,
                };
                let mut commands = Vec::new();
                if let Some(i) = &item {
                    for c in v.commands(&CommandFilter {
                        item: Some(i.id.clone()),
                        statuses: vec![CommandStatus::Suggested, CommandStatus::Approved, CommandStatus::Running],
                        ..CommandFilter::default()
                    })? {
                        if PR_KINDS.iter().any(|k| k.as_str() == c.kind) {
                            commands.push(json!({"id": c.id, "kind": c.kind, "status": c.status.as_str(), "level": c.level}));
                        }
                    }
                }
                let t = &snap["threads"];
                let row = json!({
                    "repo": pr.repo(),
                    "number": pr.number,
                    "url": host_ok.then(|| format!("https://{host}/{}/{}/pull/{}", pr.owner, pr.name, pr.number)),
                    "title": snap["title"],
                    "branch": snap["branch"],
                    "base": snap["base"],
                    "draft": snap["draft"],
                    "state": state,
                    "head": f.head,
                    "checks": snap["checks"],
                    "mergeable": snap["mergeable"],
                    "behind": snap["behind"],
                    "review": snap["review"],
                    "threads": {"unresolved": t["unresolved"], "counted": t["counted"].as_array().map(Vec::len)},
                    "created_at": snap["created_at"],
                    "updated_at": snap["updated_at"],
                    "additions": snap["additions"],
                    "deletions": snap["deletions"],
                    "author": snap["author"],
                    "ticket": ticket(re.as_ref(), &snap),
                    "need": need(&snap, item.as_ref()),
                    "item": item.as_ref().map(|i| json!({"id": i.id, "plan": i.plan_id, "state": i.state.as_str(), "title": i.title})),
                    "session": session,
                    "commands": commands,
                });
                match state.as_str() {
                    "open" => open.push(row),
                    "merged" => {
                        let at = snap["updated_at"].as_str().and_then(|t| parse_ms(t).ok()).unwrap_or(0);
                        if now - at <= MERGED_DAYS * 86_400_000 {
                            merged.push(row);
                        }
                    }
                    _ => {}
                }
            }
            merged.sort_by(|a, b| b["updated_at"].as_str().cmp(&a["updated_at"].as_str()));
            Ok::<_, herd_store::Error>(json!({
                "prs": open,
                "merged": merged,
                "fetched_at": fetched.map(format_ms),
            }))
        })
        .await
        .map_err(store_error)?;
    let mut r = r;
    r["forge"] = json!(forge);
    r["forge_why"] = json!(forge_why);
    r["host"] = json!(host);
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pr_needs_what_v1_said_it_needs() {
        let base = json!({"draft": false, "checks": {"state": "success"}, "mergeable": "yes", "review": "none",
                          "threads": {"unresolved": 0, "counted": []}});
        assert_eq!(need(&base, None), "review");
        let mut v = base.clone();
        v["review"] = json!("approved");
        assert_eq!(need(&v, None), "ready");
        v["mergeable"] = json!("conflict");
        assert_eq!(need(&v, None), "action");
        let mut v = base.clone();
        v["checks"]["state"] = json!("failure");
        assert_eq!(need(&v, None), "action");
        let mut v = base.clone();
        v["threads"] = json!({"unresolved": 1});
        assert_eq!(
            need(&v, None),
            "action",
            "a brief read counts unresolved threads"
        );
        let mut v = base.clone();
        v["threads"] = json!({"unresolved": 1, "counted": []});
        assert_eq!(
            need(&v, None),
            "review",
            "a full read counts only threads that count"
        );
        let mut v = base.clone();
        v["draft"] = json!(true);
        v["mergeable"] = json!("conflict");
        assert_eq!(need(&v, None), "draft", "a draft's conflict waits");
    }
}

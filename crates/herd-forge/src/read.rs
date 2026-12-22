//! Reading the answer of a poll into PR facts (data.md section 6, the `forge` source).
//!
//! The snapshot holds the fields data.md names (`state`, `draft`, `visibility`, `head`,
//! `base`, `mergeable`, `behind`, `checks` with the commit they ran on, `review`, `threads`,
//! `merged_sha`) and, for the
//! board's PRs page, `branch`, `title`, `author`, `created_at`, `updated_at`, `additions`,
//! `deletions` and `full` (the threads were read in full, so `threads.counted` is known). A PR
//! read in full also has `files` (the paths it changes at its head, at most
//! [`crate::query::FILES_FIRST`]), `files_total` (how many it changes in all) and `labels`,
//! which the lanes read, and `commits` (who made each of its latest commits) and
//! `base_checks` (the checks of its base branch's head), which the breakers read.
//! Text inside it stays as GitHub gave it; the board renders it as text (W2).
//!
//! Which review threads count (`[review]`): a thread counts when it is
//! not resolved, the author of its first comment counts, and it is not handled. An author
//! counts when `thread_authors` is `anyone`, or their association is `OWNER`, `MEMBER` or
//! `COLLABORATOR`; a bot counts only when `allow_bots` names it. A thread is handled when a
//! comment by the PR's author follows the last comment of anyone else who counts. A thread
//! the PR's author started stays counted until it is resolved: herd cannot tell the owner's
//! own review note from the worker's answer when both write as the same account.

use std::collections::BTreeMap;

use herd_protocol::parse_ms;
use serde_json::{json, Value};

use crate::query::{Ask, BaseRef, PrRef, MAX_BASES, MAX_ITEM_PRS};

/// The `[review]` settings that decide which threads count.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    /// `thread_authors = "anyone"`.
    pub anyone: bool,
    /// `allow_bots`: bot logins whose threads count (with or without `[bot]`).
    pub allow_bots: Vec<String>,
}

/// One PR as the forge answered it.
#[derive(Clone, Debug, PartialEq)]
pub struct PrFact {
    /// Which PR.
    pub pr: PrRef,
    /// The head commit (the fact's `head`).
    pub head: String,
    /// The snapshot (data.md section 6, with the additions named above).
    pub snapshot: Value,
}

/// What one answer holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    /// Every PR read: the search's briefly, item PRs in full (a full read wins).
    pub facts: Vec<PrFact>,
    /// Item PRs GitHub did not return (no such repository or PR, or no access): their
    /// previous snapshot stays.
    pub missing: Vec<PrRef>,
    /// GitHub's error messages next to the data, at most three.
    pub errors: Vec<String>,
    /// The rate-limit cost of the query, when GitHub said.
    pub cost: Option<i64>,
    /// The newest commits of each base branch asked for that GitHub returned, newest first.
    pub histories: Vec<(BaseRef, Vec<BaseCommit>)>,
}

/// One commit of a base branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BaseCommit {
    /// Its sha.
    pub oid: String,
    /// Its whole message.
    pub message: String,
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// Reads a whole answer.
pub fn read(answer: &Value, ask: &Ask, rules: &Rules) -> Answer {
    let mut out = Answer::default();
    if let Some(errs) = answer.get("errors").and_then(Value::as_array) {
        out.errors = errs
            .iter()
            .filter_map(|e| s(e, "message"))
            .take(3)
            .map(|m| m.chars().take(200).collect())
            .collect();
    }
    let data = answer.get("data").cloned().unwrap_or(Value::Null);
    out.cost = data.pointer("/rateLimit/cost").and_then(Value::as_i64);
    let mut by: BTreeMap<PrRef, PrFact> = BTreeMap::new();
    if let Some(nodes) = data.pointer("/search/nodes").and_then(Value::as_array) {
        for n in nodes {
            if let Some(f) = fact(n, false, rules) {
                by.insert(f.pr.clone(), f);
            }
        }
    }
    for (i, want) in ask.prs.iter().take(MAX_ITEM_PRS).enumerate() {
        let node = data.pointer(&format!("/p{i}/pullRequest"));
        match node.and_then(|n| fact(n, true, rules)) {
            Some(f) if f.pr == *want => {
                by.insert(f.pr.clone(), f);
            }
            _ => out.missing.push(want.clone()),
        }
    }
    out.facts = by.into_values().collect();
    for (i, base) in ask.bases.iter().take(MAX_BASES).enumerate() {
        let Some(nodes) = data
            .pointer(&format!("/h{i}/ref/target/history/nodes"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        let commits = nodes
            .iter()
            .filter_map(|n| {
                Some(BaseCommit {
                    oid: s(n, "oid")?.to_string(),
                    message: s(n, "message").unwrap_or_default().to_string(),
                })
            })
            .collect();
        out.histories.push((base.clone(), commits));
    }
    out
}

/// One PR node into a fact; None when it is not a PR node.
pub fn fact(n: &Value, full: bool, rules: &Rules) -> Option<PrFact> {
    let repo = n
        .pointer("/repository/nameWithOwner")
        .and_then(Value::as_str)?;
    let number = n.get("number").and_then(Value::as_i64)?;
    let pr = PrRef::new(repo, number)?;
    let head = s(n, "headRefOid").unwrap_or_default().to_string();
    let state = match s(n, "state") {
        Some("MERGED") => "merged",
        Some("CLOSED") => "closed",
        _ => "open",
    };
    let visibility = match n.pointer("/repository/visibility").and_then(Value::as_str) {
        Some("PUBLIC") => "public",
        _ => "private",
    };
    let mergeable = match s(n, "mergeable") {
        Some("MERGEABLE") => "yes",
        Some("CONFLICTING") => "conflict",
        _ => "unknown",
    };
    let review = match s(n, "reviewDecision") {
        Some("APPROVED") => "approved",
        Some("CHANGES_REQUESTED") => "changes_requested",
        _ => "none",
    };
    let author = n
        .pointer("/author/login")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let threads = if full {
        threads_full(n, author, rules)
    } else {
        threads_brief(n)
    };
    let mut snapshot = json!({
        "state": state,
        "draft": n.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        "visibility": visibility,
        "head": head,
        "base": s(n, "baseRefName").unwrap_or_default(),
        "branch": s(n, "headRefName").unwrap_or_default(),
        "mergeable": mergeable,
        "behind": s(n, "mergeStateStatus") == Some("BEHIND"),
        "checks": checks(n),
        "review": review,
        "threads": threads,
        "merged_sha": n.pointer("/mergeCommit/oid").and_then(Value::as_str),
        "title": s(n, "title").unwrap_or_default(),
        "author": author,
        "created_at": s(n, "createdAt"),
        "updated_at": s(n, "updatedAt"),
        "additions": n.get("additions").and_then(Value::as_i64).unwrap_or(0),
        "deletions": n.get("deletions").and_then(Value::as_i64).unwrap_or(0),
        "full": full,
    });
    // The head commit's tree: two heads with one tree hold the same files.
    if let Some(tree) = n
        .pointer("/commits/nodes/0/commit/tree/oid")
        .and_then(Value::as_str)
    {
        snapshot["tree"] = json!(tree);
    }
    if full {
        // GitHub may answer a pull request without its files or labels (both are nullable).
        // Then the snapshot leaves them out, read as "not read", never as none.
        let names = |path: &str, key: &str| -> Option<Vec<Value>> {
            n.pointer(path)
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| x.get(key).cloned()).collect())
        };
        if let Some(files) = names("/files/nodes", "path") {
            let total = n
                .pointer("/files/totalCount")
                .and_then(Value::as_u64)
                .unwrap_or(files.len() as u64)
                .max(files.len() as u64);
            snapshot["files"] = json!(files);
            snapshot["files_total"] = json!(total);
        }
        if let Some(labels) = names("/labels/nodes", "name") {
            snapshot["labels"] = json!(labels);
        }
        if let Some(made) = n.pointer("/made/nodes").and_then(Value::as_array) {
            let commits: Vec<Value> = made
                .iter()
                .filter_map(|c| c.get("commit"))
                .filter_map(|c| Some(json!({"sha": s(c, "oid")?, "by": maker(c)})))
                .collect();
            snapshot["commits"] = json!(commits);
        }
        if let Some(target) = n
            .pointer("/baseRef/target")
            .filter(|t| t.get("oid").is_some())
        {
            snapshot["base_checks"] = summary(
                target.get("statusCheckRollup").filter(|r| r.is_object()),
                s(target, "oid"),
            );
        }
    }
    Some(PrFact { pr, head, snapshot })
}

/// GitHub's own account for the commits it makes for a person on the web (an edit, a
/// suggestion applied, a branch updated): such a commit is that person's.
const WEB_FLOW: &str = "web-flow";

/// Who made a commit: the account GitHub ties its committer to, or its author's when GitHub
/// committed it for them on the web. A bot GitHub ties to no account is named as it signs
/// (`name[bot]`). `None`: GitHub ties it to no account, so herd can't tell.
fn maker(c: &Value) -> Option<String> {
    let login = |who: &str| {
        c.pointer(&format!("/{who}/user/login"))
            .and_then(Value::as_str)
    };
    let who = match login("committer") {
        Some(l) if l.eq_ignore_ascii_case(WEB_FLOW) => "author",
        _ => "committer",
    };
    if let Some(l) = login(who).filter(|l| !l.is_empty()) {
        return Some(l.to_string());
    }
    c.pointer(&format!("/{who}/name"))
        .and_then(Value::as_str)
        .filter(|n| n.ends_with("[bot]"))
        .map(str::to_string)
}

/// At most this many characters of a failing check's own line are kept.
pub const ERROR_MAX: usize = 200;

/// The first line of a check's own result, trimmed, with runs of spaces made one and cut to
/// [`ERROR_MAX`] characters; `None` when it says nothing.
fn first_line(text: Option<&str>) -> Option<String> {
    let line = text?.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(line.chars().take(ERROR_MAX).collect())
}

/// `checks`: the rollup of the PR's head (`success`, `failure`, `pending`, `none`), the names
/// of the checks that failed and, when one of them says more than its name, `error`: the first
/// line of the first such check by name (a check run's title, a status's description). Also
/// `sha`, the commit GitHub attached the rollup to, so a reader can tell checks of an older
/// head from the head's own, and `pending`, the names of the checks still running (each left
/// out when there is none).
///
/// The rollup is the PR's own (`statusCheckRollup`, the head ref's). An answer without one
/// falls back to the rollup of the last commit GitHub lists, which is not always the head.
fn checks(n: &Value) -> Value {
    let (roll, sha) = match n.get("statusCheckRollup").filter(|r| r.is_object()) {
        Some(r) => (Some(r), r.pointer("/commit/oid").and_then(Value::as_str)),
        None => (
            n.pointer("/commits/nodes/0/commit/statusCheckRollup"),
            n.pointer("/commits/nodes/0/commit/oid")
                .and_then(Value::as_str),
        ),
    };
    summary(roll, sha)
}

/// A rollup of checks on the commit `sha`, in the shape of [`checks`].
fn summary(roll: Option<&Value>, sha: Option<&str>) -> Value {
    let state = match roll.and_then(|r| s(r, "state")) {
        Some("SUCCESS") => "success",
        Some("FAILURE" | "ERROR") => "failure",
        Some("PENDING" | "EXPECTED") => "pending",
        _ => "none",
    };
    let mut failed: Vec<String> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut lines: Vec<(String, String)> = Vec::new();
    if let Some(ctx) = roll
        .and_then(|r| r.pointer("/contexts/nodes"))
        .and_then(Value::as_array)
    {
        for c in ctx {
            let (name, bad, running, said) = match s(c, "__typename") {
                Some("StatusContext") => (
                    s(c, "context"),
                    matches!(s(c, "state"), Some("FAILURE" | "ERROR")),
                    matches!(s(c, "state"), Some("PENDING" | "EXPECTED")),
                    s(c, "description"),
                ),
                _ => (
                    s(c, "name"),
                    matches!(
                        s(c, "conclusion"),
                        Some(
                            "FAILURE"
                                | "TIMED_OUT"
                                | "CANCELLED"
                                | "ACTION_REQUIRED"
                                | "STARTUP_FAILURE"
                        )
                    ),
                    s(c, "status").is_some_and(|st| st != "COMPLETED"),
                    s(c, "title"),
                ),
            };
            if let (Some(name), true) = (name, running) {
                if !pending.iter().any(|p| p == name) {
                    pending.push(name.to_string());
                }
            }
            if let (Some(name), true) = (name, bad) {
                if !failed.iter().any(|f| f == name) {
                    failed.push(name.to_string());
                }
                if let Some(line) = first_line(said) {
                    lines.push((name.to_string(), line));
                }
            }
        }
    }
    failed.sort();
    pending.sort();
    lines.sort();
    let mut out = json!({"state": state, "failed": failed});
    if let Some((_, line)) = lines.into_iter().next() {
        out["error"] = json!(line);
    }
    if !pending.is_empty() {
        out["pending"] = json!(pending);
    }
    if let Some(sha) = sha.filter(|s| !s.is_empty()) {
        out["sha"] = json!(sha);
    }
    out
}

fn threads_brief(n: &Value) -> Value {
    let open = n
        .pointer("/reviewThreads/nodes")
        .and_then(Value::as_array)
        .map(|t| {
            t.iter()
                .filter(|x| x.get("isResolved") == Some(&Value::Bool(false)))
                .count()
        })
        .unwrap_or(0);
    json!({"unresolved": open})
}

/// One comment as the rules see it.
struct Comment {
    id: String,
    login: String,
    bot: bool,
    assoc: String,
    at: String,
}

fn comment(c: &Value) -> Option<Comment> {
    Some(Comment {
        id: s(c, "id")?.to_string(),
        login: c
            .pointer("/author/login")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        bot: c.pointer("/author/__typename").and_then(Value::as_str) == Some("Bot"),
        assoc: s(c, "authorAssociation").unwrap_or_default().to_string(),
        at: s(c, "createdAt").unwrap_or_default().to_string(),
    })
}

impl Rules {
    /// The author of `c` counts.
    fn counts(&self, c: &Comment) -> bool {
        if c.login.is_empty() {
            return false;
        }
        if c.bot {
            let bare = c.login.trim_end_matches("[bot]");
            return self.allow_bots.iter().any(|b| {
                let b = b.trim_start_matches('@').trim_end_matches("[bot]");
                b.eq_ignore_ascii_case(bare)
            });
        }
        self.anyone || matches!(c.assoc.as_str(), "OWNER" | "MEMBER" | "COLLABORATOR")
    }
}

fn ms(t: &str) -> i64 {
    parse_ms(t).unwrap_or(0)
}

/// `threads` read in full: `unresolved`, `counted` (ids of the threads that count),
/// `newest` (the id of the newest comment that counts, in those threads) and `newest_at`,
/// and `list` (each counted thread's id, file, line and the URL of its first comment).
fn threads_full(n: &Value, pr_author: &str, rules: &Rules) -> Value {
    let mut unresolved = 0;
    let mut counted = Vec::new();
    let mut list = Vec::new();
    let mut newest: Option<(i64, String, String)> = None;
    let nodes = n
        .pointer("/reviewThreads/nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for t in &nodes {
        if t.get("isResolved") != Some(&Value::Bool(false)) {
            continue;
        }
        unresolved += 1;
        let Some(id) = s(t, "id") else { continue };
        let first = t
            .pointer("/first/nodes/0")
            .and_then(comment)
            .filter(|c| rules.counts(c));
        let Some(first) = first else { continue };
        // The thread's comments in time order: its first and its latest few.
        let mut cs: Vec<Comment> = vec![];
        let mut seen = std::collections::HashSet::new();
        let recent = t
            .pointer("/recent/nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for c in std::iter::once(t.pointer("/first/nodes/0").cloned().unwrap_or(Value::Null))
            .chain(recent)
        {
            if let Some(c) = comment(&c) {
                if seen.insert(c.id.clone()) {
                    cs.push(c);
                }
            }
        }
        cs.sort_by_key(|c| ms(&c.at));
        let by_author =
            |c: &Comment| !pr_author.is_empty() && c.login.eq_ignore_ascii_case(pr_author);
        let last_reviewer = cs.iter().rposition(|c| rules.counts(c) && !by_author(c));
        let handled = match last_reviewer {
            Some(i) => cs[i + 1..].iter().any(by_author),
            // Only the PR's author wrote in it: open until resolved.
            None => false,
        };
        if handled {
            continue;
        }
        counted.push(id.to_string());
        let mark = match last_reviewer {
            Some(i) => &cs[i],
            None => cs.iter().rev().find(|c| rules.counts(c)).unwrap_or(&first),
        };
        let at = ms(&mark.at);
        if newest.as_ref().is_none_or(|(t0, _, _)| at > *t0) {
            newest = Some((at, mark.id.clone(), mark.at.clone()));
        }
        list.push(json!({
            "id": id,
            "path": s(t, "path"),
            "line": t.get("line").and_then(Value::as_i64),
            "url": t.pointer("/first/nodes/0/url").and_then(Value::as_str),
        }));
    }
    json!({
        "unresolved": unresolved,
        "counted": counted,
        "newest": newest.as_ref().map(|n| n.1.clone()),
        "newest_at": newest.as_ref().map(|n| n.2.clone()),
        "list": list,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic PR node in GitHub's shape (no real data).
    fn node() -> Value {
        json!({
            "number": 12, "title": "Add the widget", "state": "OPEN", "isDraft": false,
            "createdAt": "2026-11-27T09:00:00Z", "updatedAt": "2026-11-27T10:00:00Z",
            "headRefName": "example-user/acme-123-widget", "headRefOid": "9f2c1ab0000000000000000000000000000000aa",
            "baseRefName": "main", "additions": 40, "deletions": 3,
            "author": {"login": "example-user"},
            "repository": {"nameWithOwner": "example-org/app", "visibility": "PRIVATE"},
            "mergeable": "CONFLICTING", "mergeStateStatus": "BEHIND", "reviewDecision": "CHANGES_REQUESTED",
            "mergeCommit": null,
            "commits": {"nodes": [{"commit": {"oid": "9f2c1ab", "statusCheckRollup": {"state": "FAILURE",
                "contexts": {"nodes": [
                    {"__typename": "CheckRun", "name": "build", "conclusion": "FAILURE", "status": "COMPLETED"},
                    {"__typename": "CheckRun", "name": "lint", "conclusion": "SUCCESS", "status": "COMPLETED"},
                    {"__typename": "StatusContext", "context": "ci/legacy", "state": "ERROR"},
                    {"__typename": "CheckRun", "name": "build", "conclusion": "FAILURE", "status": "COMPLETED"}
                ]}}}}]},
            "reviewThreads": {"nodes": []}
        })
    }

    fn c(id: &str, login: &str, assoc: &str, at: &str) -> Value {
        json!({"id": id, "author": {"login": login, "__typename": "User"}, "authorAssociation": assoc,
               "createdAt": at, "url": format!("https://github.example/{id}")})
    }

    fn thread(id: &str, resolved: bool, comments: Vec<Value>) -> Value {
        json!({"id": id, "isResolved": resolved, "path": "src/widget.rs", "line": 7,
               "first": {"nodes": [comments[0].clone()]}, "recent": {"nodes": comments}})
    }

    #[test]
    fn a_pr_node_becomes_the_snapshot_of_data_md() {
        let f = fact(&node(), false, &Rules::default()).unwrap();
        assert_eq!(f.pr.subject(), "pr:example-org/app#12");
        assert_eq!(f.head, "9f2c1ab0000000000000000000000000000000aa");
        let v = &f.snapshot;
        assert_eq!(v["state"], "open");
        assert_eq!(v["visibility"], "private");
        assert_eq!(v["mergeable"], "conflict");
        assert_eq!(v["behind"], true);
        assert_eq!(v["review"], "changes_requested");
        assert_eq!(
            v["checks"],
            json!({"state": "failure", "failed": ["build", "ci/legacy"], "sha": "9f2c1ab"})
        );
        assert_eq!(v["branch"], "example-user/acme-123-widget");
        assert_eq!(v["full"], false);
        assert_eq!(v["threads"], json!({"unresolved": 0}));
        // A brief read says nothing of files or labels: not "none".
        assert!(v.get("files").is_none() && v.get("labels").is_none(), "{v}");
        let mut merged = node();
        merged["state"] = json!("MERGED");
        merged["mergeCommit"] = json!({"oid": "abc1234"});
        let m = fact(&merged, false, &Rules::default()).unwrap();
        assert_eq!(
            (
                m.snapshot["state"].as_str(),
                m.snapshot["merged_sha"].as_str()
            ),
            (Some("merged"), Some("abc1234"))
        );
    }

    #[test]
    fn a_failing_check_gives_its_first_line_and_the_head_its_tree() {
        // What the breakers read: the first line a failing check says beyond its name (by
        // name, so the order GitHub lists them in changes nothing), and the head's tree.
        let mut n = node();
        n["commits"]["nodes"][0]["commit"]["tree"] = json!({"oid": "4b825dc"});
        n["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"] = json!([
            {"__typename": "StatusContext", "context": "ci/legacy", "state": "ERROR",
             "description": "  Build   failed:\n  3 tests"},
            {"__typename": "CheckRun", "name": "lint", "conclusion": "SUCCESS", "title": "all good"},
            {"__typename": "CheckRun", "name": "build", "conclusion": "FAILURE",
             "title": "\nerror[E0308]: mismatched types\nmore"}
        ]);
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert_eq!(
            v["checks"],
            json!({"state": "failure", "failed": ["build", "ci/legacy"],
                   "error": "error[E0308]: mismatched types", "sha": "9f2c1ab"})
        );
        assert_eq!(v["tree"], "4b825dc");
        // A check that says nothing more than its name gives no line, and a passing one none.
        n["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"][2]["title"] =
            Value::Null;
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert_eq!(v["checks"]["error"], "Build failed:");
        let long = "x".repeat(500);
        n["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"][0]
            ["description"] = json!(long);
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert_eq!(v["checks"]["error"].as_str().unwrap().len(), ERROR_MAX);
        assert!(fact(&node(), true, &Rules::default())
            .unwrap()
            .snapshot
            .get("tree")
            .is_none());
    }

    #[test]
    fn threads_count_by_author_association_bots_and_answers() {
        let mut n = node();
        n["reviewThreads"]["nodes"] = json!([
            // A collaborator's thread, unanswered: counts.
            thread(
                "T_1",
                false,
                vec![c(
                    "C_1",
                    "reviewer-a",
                    "COLLABORATOR",
                    "2026-11-27T10:01:00Z"
                )]
            ),
            // A collaborator's thread the PR's author answered after it: handled.
            thread(
                "T_2",
                false,
                vec![
                    c("C_2", "reviewer-a", "MEMBER", "2026-11-27T10:02:00Z"),
                    c("C_3", "example-user", "OWNER", "2026-11-27T10:03:00Z")
                ]
            ),
            // Answered, then the reviewer wrote again: counts, and is the newest activity.
            thread(
                "T_3",
                false,
                vec![
                    c("C_4", "reviewer-b", "OWNER", "2026-11-27T10:04:00Z"),
                    c("C_5", "example-user", "OWNER", "2026-11-27T10:05:00Z"),
                    c("C_6", "reviewer-b", "OWNER", "2026-11-27T10:06:00Z")
                ]
            ),
            // A bystander's thread: does not count.
            thread(
                "T_4",
                false,
                vec![c("C_7", "passer-by", "NONE", "2026-11-27T10:07:00Z")]
            ),
            // Resolved: does not count.
            thread(
                "T_5",
                true,
                vec![c(
                    "C_8",
                    "reviewer-a",
                    "COLLABORATOR",
                    "2026-11-27T10:08:00Z"
                )]
            ),
            // The PR's author's own note: counts until resolved.
            thread(
                "T_6",
                false,
                vec![c("C_9", "example-user", "OWNER", "2026-11-27T09:30:00Z")]
            ),
            // A bot the profile allows, and one it does not.
            thread(
                "T_7",
                false,
                vec![
                    json!({"id": "C_10", "author": {"login": "review-helper", "__typename": "Bot"},
                "authorAssociation": "NONE", "createdAt": "2026-11-27T09:40:00Z"})
                ]
            ),
            thread(
                "T_8",
                false,
                vec![
                    json!({"id": "C_11", "author": {"login": "other-bot", "__typename": "Bot"},
                "authorAssociation": "NONE", "createdAt": "2026-11-27T09:41:00Z"})
                ]
            ),
        ]);
        let rules = Rules {
            anyone: false,
            allow_bots: vec!["review-helper[bot]".into()],
        };
        let f = fact(&n, true, &rules).unwrap();
        let t = &f.snapshot["threads"];
        assert_eq!(t["unresolved"], 7, "{t}");
        assert_eq!(t["counted"], json!(["T_1", "T_3", "T_6", "T_7"]), "{t}");
        assert_eq!(t["newest"], "C_6");
        assert_eq!(t["newest_at"], "2026-11-27T10:06:00Z");
        assert_eq!(
            t["list"][0],
            json!({"id": "T_1", "path": "src/widget.rs", "line": 7, "url": "https://github.example/C_1"})
        );
        // "anyone" counts the bystander too; bots still need allow_bots.
        let f = fact(
            &n,
            true,
            &Rules {
                anyone: true,
                allow_bots: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            f.snapshot["threads"]["counted"],
            json!(["T_1", "T_3", "T_4", "T_6"])
        );
    }

    #[test]
    fn the_checks_are_the_heads_own_and_say_which_commit_they_ran_on() {
        // The PR's own rollup wins over the last commit GitHub lists, which after a rebase
        // can be an older one; `sha` says which commit the checks ran on, and `pending` names
        // what still runs.
        let head = "9f2c1ab0000000000000000000000000000000aa";
        let mut n = node();
        n["statusCheckRollup"] = json!({"commit": {"oid": head}, "state": "PENDING",
        "contexts": {"nodes": [
            {"__typename": "CheckRun", "name": "build", "status": "IN_PROGRESS", "conclusion": null},
            {"__typename": "CheckRun", "name": "lint", "status": "COMPLETED", "conclusion": "SUCCESS"},
            {"__typename": "StatusContext", "context": "merge-queue", "state": "PENDING"}
        ]}});
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert_eq!(
            v["checks"],
            json!({"state": "pending", "failed": [], "pending": ["build", "merge-queue"],
                   "sha": head})
        );
        // An older head's rollup says so: its sha is not the head.
        n["statusCheckRollup"]["commit"]["oid"] = json!("1111111000000000000000000000000000000000");
        n["statusCheckRollup"]["state"] = json!("SUCCESS");
        n["statusCheckRollup"]["contexts"]["nodes"] = json!([]);
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert_eq!(
            v["checks"]["sha"],
            "1111111000000000000000000000000000000000"
        );
        assert_ne!(v["checks"]["sha"], v["head"]);
    }

    #[test]
    fn a_full_read_holds_the_files_and_labels() {
        let mut n = node();
        n["labels"] = json!({"nodes": [{"name": "risk:30"}, {"name": "complexity:8"}]});
        n["files"] = json!({"totalCount": 3, "nodes": [{"path": ".github/workflows/ci.yml"}, {"path": "src/widget.rs"}]});
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert_eq!(v["labels"], json!(["risk:30", "complexity:8"]));
        assert_eq!(
            v["files"],
            json!([".github/workflows/ci.yml", "src/widget.rs"])
        );
        assert_eq!(v["files_total"], 3, "GitHub's count, not the listed one");
        // A PR that changes nothing, with no labels.
        let mut n = node();
        n["labels"] = json!({"nodes": []});
        n["files"] = json!({"totalCount": 0, "nodes": []});
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert_eq!(
            (&v["files"], &v["files_total"], &v["labels"]),
            (&json!([]), &json!(0), &json!([]))
        );
    }

    /// A commit node: `committer` and `author` each `(name, login)`, the login null when
    /// GitHub ties the signature to no account.
    fn commit(oid: &str, committer: (&str, Option<&str>), author: (&str, Option<&str>)) -> Value {
        let who = |(name, login): (&str, Option<&str>)| {
            let user = login.map(|l| json!({"login": l}));
            json!({"name": name, "user": user})
        };
        json!({"commit": {"oid": oid, "committer": who(committer), "author": who(author)}})
    }

    #[test]
    fn a_full_read_says_who_made_each_commit() {
        // What the breaker on a commit the worker didn't make reads.
        let mut n = node();
        n["made"] = json!({"nodes": [
            // Made and pushed by the account herd runs as.
            commit("a1", ("Ex Ample", Some("example-user")), ("Ex Ample", Some("example-user"))),
            // Someone else's commit the worker rebased: the worker committed it.
            commit("a2", ("Ex Ample", Some("example-user")), ("Other", Some("other-person"))),
            // Someone else's push.
            commit("a3", ("Other", Some("other-person")), ("Other", Some("other-person"))),
            // A suggestion another person applied on GitHub: GitHub commits it for them.
            commit("a4", ("GitHub", Some("web-flow")), ("Other", Some("other-person"))),
            // A tool, which GitHub ties to no account.
            commit("a5", ("GitHub", Some("web-flow")), ("dependabot[bot]", None)),
            commit("a6", ("ci-bot[bot]", None), ("ci-bot[bot]", None)),
            // An address GitHub knows no account for: herd can't tell.
            commit("a7", ("Someone", None), ("Someone", None)),
        ]});
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert_eq!(
            v["commits"],
            json!([
                {"sha": "a1", "by": "example-user"},
                {"sha": "a2", "by": "example-user"},
                {"sha": "a3", "by": "other-person"},
                {"sha": "a4", "by": "other-person"},
                {"sha": "a5", "by": "dependabot[bot]"},
                {"sha": "a6", "by": "ci-bot[bot]"},
                {"sha": "a7", "by": null},
            ])
        );
        // Without the read, no list: not "no commits".
        let v = fact(&node(), true, &Rules::default()).unwrap().snapshot;
        assert!(v.get("commits").is_none(), "{v}");
        // A brief read never has it.
        assert!(fact(&n, false, &Rules::default())
            .unwrap()
            .snapshot
            .get("commits")
            .is_none());
    }

    #[test]
    fn a_full_read_holds_the_checks_of_the_base_branchs_head() {
        let mut n = node();
        let runs = json!([
            {"__typename": "CheckRun", "name": "test", "conclusion": "FAILURE",
             "status": "COMPLETED", "title": "3 tests failed"},
            {"__typename": "CheckRun", "name": "lint", "conclusion": "SUCCESS",
             "status": "COMPLETED"}
        ]);
        let roll = json!({"state": "FAILURE", "contexts": {"nodes": runs}});
        n["baseRef"] = json!({"target": {"oid": "b0b0b0b", "statusCheckRollup": roll}});
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert_eq!(
            v["base_checks"],
            json!({"state": "failure", "failed": ["test"], "error": "3 tests failed",
                   "sha": "b0b0b0b"})
        );
        // A base head without checks reads as none; a base GitHub didn't give, not at all.
        n["baseRef"]["target"]["statusCheckRollup"] = Value::Null;
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert_eq!(
            v["base_checks"],
            json!({"state": "none", "failed": [], "sha": "b0b0b0b"})
        );
        n["baseRef"] = Value::Null;
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert!(v.get("base_checks").is_none(), "{v}");
    }

    /// GitHub may answer a pull request with `files` or `labels` null. herd once stored that
    /// as "changes no files" and "no labels", which ruled every hard stop out.
    #[test]
    fn a_full_read_without_files_or_labels_leaves_them_unread() {
        let mut n = node();
        n["labels"] = Value::Null;
        n["files"] = Value::Null;
        let v = fact(&n, true, &Rules::default()).unwrap().snapshot;
        assert_eq!(v["full"], true);
        for k in ["files", "files_total", "labels"] {
            assert!(v.get(k).is_none(), "{k}: {v}");
        }
    }

    #[test]
    fn an_answer_merges_the_search_and_the_item_reads() {
        let ask = Ask {
            account: "example-user".into(),
            owners: vec!["example-org".into()],
            search: true,
            prs: vec![
                PrRef::new("example-org/app", 12).unwrap(),
                PrRef::new("example-org/gone", 3).unwrap(),
            ],
            bases: vec![
                BaseRef::of(&PrRef::new("example-org/app", 12).unwrap(), "main"),
                BaseRef::of(&PrRef::new("example-org/app", 12).unwrap(), "gone"),
            ],
        };
        let mut other = node();
        other["number"] = json!(40);
        let answer = json!({
            "data": {
                "search": {"nodes": [node(), other, {}]},
                "p0": {"pullRequest": node()},
                "p1": null,
                "h0": {"ref": {"target": {"history": {"nodes": [
                    {"oid": "c2", "message": "Revert \"Change 12\""},
                    {"oid": "c1", "message": "Change 12 (#12)"}
                ]}}}},
                "h1": {"ref": null},
                "rateLimit": {"cost": 3, "remaining": 4990}
            },
            "errors": [{"message": "Could not resolve to a Repository with the name 'example-org/gone'."}]
        });
        let a = read(&answer, &ask, &Rules::default());
        assert_eq!(a.facts.len(), 2);
        let twelve = a.facts.iter().find(|f| f.pr.number == 12).unwrap();
        assert_eq!(
            twelve.snapshot["full"], true,
            "the item read wins over the search's"
        );
        assert_eq!(a.missing, vec![PrRef::new("example-org/gone", 3).unwrap()]);
        assert_eq!(a.errors.len(), 1);
        assert_eq!(a.cost, Some(3));
        // The branch GitHub has, newest first; one it doesn't have is left out.
        assert_eq!(a.histories.len(), 1);
        assert_eq!(a.histories[0].0.branch, "main");
        let oids: Vec<&str> = a.histories[0].1.iter().map(|c| c.oid.as_str()).collect();
        assert_eq!(oids, ["c2", "c1"]);
    }
}

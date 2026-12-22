//! The merge act's calls (profile.md section 3, "`[merge]`"): one read right before herd
//! acts, then one write, `enqueuePullRequest` (add the PR to its base's merge queue) or
//! `mergePullRequest` (merge it now). Both writes name the head the ready gate passed as
//! `expectedHeadOid`, so GitHub itself refuses when the head moved since.
//!
//! Pure builders and readers: the executor sends them through [`crate::GitHub`]. Values
//! travel as variables, never in the query text.

use serde_json::{json, Value};

use crate::query::PrRef;

/// How GitHub merges a pull request (`PullRequestMergeMethod`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// A merge commit.
    Merge,
    /// One squashed commit.
    Squash,
    /// The commits rebased onto the base.
    Rebase,
}

impl Method {
    /// GitHub's name (`MERGE`, `SQUASH`, `REBASE`).
    pub fn graphql(self) -> &'static str {
        match self {
            Method::Merge => "MERGE",
            Method::Squash => "SQUASH",
            Method::Rebase => "REBASE",
        }
    }

    /// herd's name (`merge`, `squash`, `rebase`).
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Merge => "merge",
            Method::Squash => "squash",
            Method::Rebase => "rebase",
        }
    }

    fn parse(s: &str) -> Option<Method> {
        match s {
            "MERGE" => Some(Method::Merge),
            "SQUASH" => Some(Method::Squash),
            "REBASE" => Some(Method::Rebase),
            _ => None,
        }
    }
}

const READ: &str = "query($o: String!, $r: String!, $n: Int!) { repository(owner: $o, name: $r) \
{ mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed viewerDefaultMergeMethod \
pullRequest(number: $n) { id state isDraft headRefOid reviewDecision isInMergeQueue \
isMergeQueueEnabled statusCheckRollup { commit { oid } state } } } }";

const ENQUEUE: &str = "mutation($id: ID!, $sha: GitObjectID!) { enqueuePullRequest(input: \
{pullRequestId: $id, expectedHeadOid: $sha}) { mergeQueueEntry { id position } } }";

const MERGE: &str = "mutation($id: ID!, $sha: GitObjectID!, $method: PullRequestMergeMethod!) \
{ mergePullRequest(input: {pullRequestId: $id, expectedHeadOid: $sha, mergeMethod: $method}) \
{ pullRequest { state mergeCommit { oid } } } }";

/// The read right before the act: the PR as GitHub has it now, and the merge methods its
/// repository allows.
pub fn read_request(pr: &PrRef) -> Value {
    json!({"query": READ, "variables": {"o": pr.owner, "r": pr.name, "n": pr.number}})
}

/// The PR as the read right before the act found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Before {
    /// GitHub's node id, which the writes name.
    pub id: String,
    /// `open`, `merged` or `closed`.
    pub state: &'static str,
    /// A draft.
    pub draft: bool,
    /// The head commit.
    pub head: String,
    /// `approved`, `changes_requested` or `none`.
    pub review: &'static str,
    /// Already in its base's merge queue.
    pub queued: bool,
    /// Its base has a merge queue.
    pub queue: bool,
    /// The head's check rollup: `success`, `failure`, `pending` or `none`.
    pub checks: &'static str,
    /// The commit that rollup is attached to.
    pub checks_sha: Option<String>,
    /// The methods the repository allows.
    pub allowed: Vec<Method>,
    /// GitHub's default for this account in this repository (`viewerDefaultMergeMethod`).
    pub default: Option<Method>,
}

impl Before {
    /// The method of a direct merge: GitHub's default when the repository allows it, else
    /// the only one it allows. Err when neither says: herd never guesses one.
    pub fn method(&self) -> Result<Method, String> {
        if let Some(m) = self.default.filter(|m| self.allowed.contains(m)) {
            return Ok(m);
        }
        match self.allowed.as_slice() {
            [one] => Ok(*one),
            [] => Err("the repository allows no merge method".into()),
            _ => Err("GitHub names no default merge method the repository allows".into()),
        }
    }
}

/// Reads the answer of [`read_request`]. Err: one line saying why there is no PR to act on.
pub fn read_before(answer: &Value) -> Result<Before, String> {
    let repo = answer
        .pointer("/data/repository")
        .filter(|r| r.is_object())
        .ok_or_else(|| errors_or(answer, "GitHub returned no such repository"))?;
    let pr = repo
        .get("pullRequest")
        .filter(|p| p.is_object())
        .ok_or_else(|| errors_or(answer, "GitHub returned no such pull request"))?;
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let id = s(pr, "id").ok_or("GitHub returned the pull request without its id")?;
    let state = match pr.get("state").and_then(Value::as_str) {
        Some("MERGED") => "merged",
        Some("CLOSED") => "closed",
        _ => "open",
    };
    let review = match pr.get("reviewDecision").and_then(Value::as_str) {
        Some("APPROVED") => "approved",
        Some("CHANGES_REQUESTED") => "changes_requested",
        _ => "none",
    };
    let roll = pr.get("statusCheckRollup").filter(|r| r.is_object());
    let checks = match roll.and_then(|r| r.get("state")).and_then(Value::as_str) {
        Some("SUCCESS") => "success",
        Some("FAILURE" | "ERROR") => "failure",
        Some("PENDING" | "EXPECTED") => "pending",
        _ => "none",
    };
    let flag = |v: &Value, k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    let allowed = [
        ("mergeCommitAllowed", Method::Merge),
        ("squashMergeAllowed", Method::Squash),
        ("rebaseMergeAllowed", Method::Rebase),
    ]
    .into_iter()
    .filter(|(k, _)| flag(repo, k))
    .map(|(_, m)| m)
    .collect();
    Ok(Before {
        id,
        state,
        draft: flag(pr, "isDraft"),
        head: s(pr, "headRefOid").unwrap_or_default(),
        review,
        queued: flag(pr, "isInMergeQueue"),
        queue: flag(pr, "isMergeQueueEnabled"),
        checks,
        checks_sha: roll
            .and_then(|r| r.pointer("/commit/oid"))
            .and_then(Value::as_str)
            .map(str::to_string),
        allowed,
        default: repo
            .get("viewerDefaultMergeMethod")
            .and_then(Value::as_str)
            .and_then(Method::parse),
    })
}

impl Before {
    /// What [`verify`] reads, from this answer. It holds no review threads: those were
    /// checked on the snapshot before.
    pub fn facts(&self) -> Facts<'_> {
        Facts {
            state: self.state,
            draft: self.draft,
            head: &self.head,
            checks: self.checks,
            checks_sha: self.checks_sha.as_deref(),
            threads: 0,
            review: self.review,
        }
    }
}

/// The PR as the merge act needs it, from the forge snapshot or the read right before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts<'a> {
    /// `open`, `merged` or `closed`.
    pub state: &'a str,
    /// A draft.
    pub draft: bool,
    /// The head commit.
    pub head: &'a str,
    /// The head's check rollup.
    pub checks: &'a str,
    /// The commit the rollup is attached to.
    pub checks_sha: Option<&'a str>,
    /// Review threads that count.
    pub threads: usize,
    /// `approved`, `changes_requested` or `none`.
    pub review: &'a str,
}

impl<'a> Facts<'a> {
    /// From a forge snapshot (data.md section 6).
    pub fn of_snapshot(snap: &'a Value) -> Facts<'a> {
        Facts {
            state: snap["state"].as_str().unwrap_or("open"),
            draft: snap["draft"] == true,
            head: snap["head"].as_str().unwrap_or_default(),
            checks: snap["checks"]["state"].as_str().unwrap_or("none"),
            checks_sha: snap["checks"]["sha"].as_str(),
            threads: snap["threads"]["counted"].as_array().map_or(0, Vec::len),
            review: snap["review"].as_str().unwrap_or("none"),
        }
    }
}

/// The first seven characters of a commit.
pub fn short(sha: &str) -> &str {
    &sha[..7.min(sha.len())]
}

/// What the PR must be for herd to merge it, or add it to the queue (`queue`), at `sha`, the
/// head its ready gate passed: open, not a draft, at that head, the head's own checks green
/// (or none), no review thread that counts, not with changes requested, and on the queue
/// path approved. Err: the reason and one line.
pub fn verify(
    pr: &PrRef,
    sha: &str,
    queue: bool,
    f: &Facts<'_>,
) -> Result<(), (&'static str, String)> {
    let name = pr.short();
    if f.state != "open" {
        return Err(("state", format!("{name} is {}", f.state)));
    }
    if f.draft {
        return Err(("draft", format!("{name} is a draft")));
    }
    if f.head != sha {
        return Err((
            "head_moved",
            format!(
                "{name} is at {} now, not at {}, the head its ready gate passed: run herd \
                 milestone draft, then herd milestone ready on the new head",
                short(f.head),
                short(sha)
            ),
        ));
    }
    if f.checks != "none" && f.checks_sha != Some(f.head) {
        return Err((
            "checks",
            format!(
                "GitHub has not reported checks on the head {} of {name} yet",
                short(f.head)
            ),
        ));
    }
    if !matches!(f.checks, "success" | "none") {
        return Err((
            "checks",
            format!("the checks of {name} are {} on {}", f.checks, short(f.head)),
        ));
    }
    if f.threads > 0 {
        return Err((
            "threads",
            format!("{name} has {} review threads that count", f.threads),
        ));
    }
    if f.review == "changes_requested" {
        return Err(("changes_requested", format!("{name} has changes requested")));
    }
    if queue && f.review != "approved" {
        return Err((
            "not_approved",
            format!("{name} waits for its approval before herd adds it to the merge queue"),
        ));
    }
    Ok(())
}

/// Adds the PR to its base's merge queue, on `sha` only.
pub fn enqueue_request(id: &str, sha: &str) -> Value {
    json!({"query": ENQUEUE, "variables": {"id": id, "sha": sha}})
}

/// Merges the PR now with `method`, on `sha` only.
pub fn merge_request(id: &str, sha: &str, method: Method) -> Value {
    json!({"query": MERGE, "variables": {"id": id, "sha": sha, "method": method.graphql()}})
}

/// What a write answered: `data.<field>` when GitHub did it, else GitHub's first error.
pub fn written(answer: &Value, field: &str) -> Result<Value, String> {
    match answer.pointer(&format!("/data/{field}")) {
        Some(v) if !v.is_null() => Ok(v.clone()),
        _ => Err(errors_or(answer, "GitHub answered with nothing")),
    }
}

/// Whether GitHub's answer to a write says the head was not the one named.
pub fn head_moved(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("head branch was modified")
        || m.contains("expected head")
        || m.contains("expectedheadoid")
}

fn errors_or(answer: &Value, fallback: &str) -> String {
    answer
        .pointer("/errors/0/message")
        .and_then(Value::as_str)
        .map(|m| m.lines().next().unwrap_or(m).chars().take(200).collect())
        .unwrap_or_else(|| fallback.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "9f2c1ab0000000000000000000000000000000aa";

    fn answer() -> Value {
        json!({"data": {"repository": {
            "mergeCommitAllowed": false, "squashMergeAllowed": true, "rebaseMergeAllowed": true,
            "viewerDefaultMergeMethod": "SQUASH",
            "pullRequest": {"id": "PR_1", "state": "OPEN", "isDraft": false, "headRefOid": HEAD,
                "reviewDecision": "APPROVED", "isInMergeQueue": false, "isMergeQueueEnabled": true,
                "statusCheckRollup": {"commit": {"oid": HEAD}, "state": "SUCCESS"}}}}})
    }

    #[test]
    fn values_travel_as_variables_and_every_write_names_the_head() {
        let pr = PrRef::new("example-org/app", 12).unwrap();
        let r = read_request(&pr);
        assert!(!r["query"].as_str().unwrap().contains("example-org"));
        assert_eq!(
            r["variables"],
            json!({"o": "example-org", "r": "app", "n": 12})
        );
        let q = enqueue_request("PR_1", HEAD);
        assert!(q["query"]
            .as_str()
            .unwrap()
            .contains("expectedHeadOid: $sha"));
        assert_eq!(q["variables"], json!({"id": "PR_1", "sha": HEAD}));
        let m = merge_request("PR_1", HEAD, Method::Squash);
        assert!(m["query"]
            .as_str()
            .unwrap()
            .contains("expectedHeadOid: $sha"));
        assert_eq!(m["variables"]["method"], "SQUASH");
    }

    #[test]
    fn the_read_gives_the_pr_and_the_allowed_methods() {
        let b = read_before(&answer()).unwrap();
        assert_eq!(
            (b.id.as_str(), b.state, b.head.as_str()),
            ("PR_1", "open", HEAD)
        );
        assert_eq!(
            (b.review, b.queue, b.queued, b.checks),
            ("approved", true, false, "success")
        );
        assert_eq!(b.checks_sha.as_deref(), Some(HEAD));
        assert_eq!(b.allowed, vec![Method::Squash, Method::Rebase]);
        assert_eq!(b.method(), Ok(Method::Squash));
        let mut none = answer();
        none["data"]["repository"]["pullRequest"] = Value::Null;
        none["errors"] = json!([{"message": "Could not resolve to a PullRequest"}]);
        assert_eq!(
            read_before(&none).unwrap_err(),
            "Could not resolve to a PullRequest"
        );
    }

    #[test]
    fn a_method_the_repository_forbids_is_never_used() {
        let mut b = read_before(&answer()).unwrap();
        // GitHub's default is one the repository no longer allows: with two others left,
        // herd does not pick one.
        b.default = Some(Method::Merge);
        assert!(b.method().is_err());
        // With one allowed, that one.
        b.allowed = vec![Method::Rebase];
        assert_eq!(b.method(), Ok(Method::Rebase));
        b.allowed.clear();
        assert!(b.method().is_err());
    }

    #[test]
    fn a_write_answers_its_field_or_githubs_error() {
        let ok = json!({"data": {"enqueuePullRequest": {"mergeQueueEntry": {"id": "MQE_1", "position": 2}}}});
        assert_eq!(
            written(&ok, "enqueuePullRequest").unwrap()["mergeQueueEntry"]["position"],
            2
        );
        let bad = json!({"data": {"mergePullRequest": null},
            "errors": [{"message": "Head branch was modified. Review and try the merge again."}]});
        let e = written(&bad, "mergePullRequest").unwrap_err();
        assert!(head_moved(&e), "{e}");
        assert!(!head_moved("Pull request is not mergeable"));
    }
}

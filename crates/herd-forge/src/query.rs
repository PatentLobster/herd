//! The one GraphQL request of a poll (one call per poll).
//!
//! Every value from outside the query text (the search string, each repository and number)
//! is a GraphQL variable, never spliced into the query. The owner's own open PRs are read
//! briefly (an unresolved-thread count, as v1 showed them); the PRs of herd's items are read
//! in full, with the review threads' first and latest comments, so the `[review]` rules can
//! count them, and with who made their latest commits and the checks of their base branch's
//! head, which the breakers read. Rate-limit cost stays low that way: nested comment connections are what costs.
//! A poll also reads the newest commits of the branches herd's graded, merged PRs went into,
//! where herd looks for reverts of them (crate::revert).

use serde_json::{json, Map, Value};

/// At most this many open PRs come back from the search.
pub const SEARCH_FIRST: u32 = 50;

/// At most this many item PRs are read in one request; the rest wait for the next poll.
pub const MAX_ITEM_PRS: usize = 40;

/// At most this many changed files are read of an item PR. The answer says how many it
/// changes in all, so a PR with more is known to be read only in part.
pub const FILES_FIRST: u32 = 100;

/// At most this many labels are read of an item PR.
pub const LABELS_FIRST: u32 = 20;

/// At most this many of an item PR's latest commits are read with who made them, for the
/// breaker on a commit the worker didn't make.
pub const COMMITS_LAST: u32 = 20;

/// At most this many of a base branch's newest commits are read, for reverts.
pub const HISTORY_FIRST: u32 = 100;

/// At most this many base branches are read in one request, the first in sort order.
pub const MAX_BASES: usize = 10;

/// A branch of a repository: where a merged pull request went.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BaseRef {
    /// The repository owner.
    pub owner: String,
    /// The repository name.
    pub name: String,
    /// The branch, as `baseRefName` gives it (`main`).
    pub branch: String,
}

impl BaseRef {
    /// The branch `branch` of a pull request's repository.
    pub fn of(pr: &PrRef, branch: &str) -> BaseRef {
        BaseRef {
            owner: pr.owner.clone(),
            name: pr.name.clone(),
            branch: branch.to_string(),
        }
    }
}

/// One pull request: `owner/name#number`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PrRef {
    /// The repository owner.
    pub owner: String,
    /// The repository name.
    pub name: String,
    /// The PR number.
    pub number: i64,
}

impl PrRef {
    /// From `owner/name` and a number; None when `repo` is not `owner/name`.
    pub fn new(repo: &str, number: i64) -> Option<PrRef> {
        let (owner, name) = repo.split_once('/')?;
        if owner.is_empty() || name.is_empty() || name.contains('/') || number <= 0 {
            return None;
        }
        Some(PrRef {
            owner: owner.to_string(),
            name: name.to_string(),
            number,
        })
    }

    /// `owner/name`.
    pub fn repo(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    /// The fact subject, `pr:owner/name#number` (data.md section 6).
    pub fn subject(&self) -> String {
        format!("pr:{}/{}#{}", self.owner, self.name, self.number)
    }

    /// `owner/name#number`, as nudges and prompts name a PR.
    pub fn short(&self) -> String {
        format!("{}/{}#{}", self.owner, self.name, self.number)
    }

    /// Parses a fact subject back.
    pub fn from_subject(s: &str) -> Option<PrRef> {
        let rest = s.strip_prefix("pr:")?;
        let (repo, n) = rest.rsplit_once('#')?;
        PrRef::new(repo, n.parse().ok()?)
    }
}

/// What one poll asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ask {
    /// The `gh` account (`[forge].account`): the search reads its open PRs.
    pub account: String,
    /// `[forge].owners`: the search reads only these owners. Empty: no search.
    pub owners: Vec<String>,
    /// Run the search (a poll does; a refresh of one PR does not).
    pub search: bool,
    /// PRs read in full: those of herd's items (at most [`MAX_ITEM_PRS`]).
    pub prs: Vec<PrRef>,
    /// Base branches whose newest [`HISTORY_FIRST`] commits are read (at most
    /// [`MAX_BASES`]).
    pub bases: Vec<BaseRef>,
}

const BASE: &str = "fragment base on PullRequest { number title state isDraft createdAt \
updatedAt mergedAt headRefName headRefOid baseRefName additions deletions author { login } \
repository { nameWithOwner visibility } mergeable mergeStateStatus reviewDecision \
mergeCommit { oid } commits(last: 1) { nodes { commit { oid tree { oid } } } } \
statusCheckRollup { commit { oid } state contexts(first: 40) { nodes { __typename \
... on CheckRun { name conclusion status title } ... on StatusContext { context state \
description } } } } }";

const BRIEF: &str =
    "fragment brief on PullRequest { ...base reviewThreads(first: 100) { nodes { isResolved } } }";

const FULL: &str = "fragment full on PullRequest { ...base reviewThreads(first: 60) { nodes { \
id isResolved path line first: comments(first: 1) { nodes { id url author { login __typename } \
authorAssociation createdAt } } recent: comments(last: 8) { nodes { id author { login \
__typename } authorAssociation createdAt } } } } labels(first: 20) { nodes { name } } \
files(first: 100) { totalCount nodes { path } } made: commits(last: 20) { nodes { commit { oid \
author { name user { login } } committer { name user { login } } } } } baseRef { target { \
... on Commit { oid statusCheckRollup { state contexts(first: 40) { nodes { __typename \
... on CheckRun { name conclusion status title } ... on StatusContext { context state \
description } } } } } } } }";

/// The search string: the account's open PRs in the owners the profile reads.
pub fn search_string(account: &str, owners: &[String]) -> String {
    let mut q = format!("is:pr is:open archived:false author:{account}");
    for o in owners {
        q.push_str(" user:");
        q.push_str(o);
    }
    q
}

/// The request body: `{"query": …, "variables": {…}}`.
pub fn request(ask: &Ask) -> Value {
    let mut vars = Map::new();
    let mut decl = Vec::new();
    let mut fields = Vec::new();
    let search = ask.search && !ask.owners.is_empty() && !ask.account.is_empty();
    if search {
        decl.push("$q: String!".to_string());
        vars.insert("q".into(), json!(search_string(&ask.account, &ask.owners)));
        fields.push(format!(
            "search(query: $q, type: ISSUE, first: {SEARCH_FIRST}) {{ nodes {{ ... on PullRequest {{ ...brief }} }} }}"
        ));
    }
    for (i, pr) in ask.prs.iter().take(MAX_ITEM_PRS).enumerate() {
        decl.push(format!("$o{i}: String!, $r{i}: String!, $n{i}: Int!"));
        vars.insert(format!("o{i}"), json!(pr.owner));
        vars.insert(format!("r{i}"), json!(pr.name));
        vars.insert(format!("n{i}"), json!(pr.number));
        fields.push(format!(
            "p{i}: repository(owner: $o{i}, name: $r{i}) {{ pullRequest(number: $n{i}) {{ ...full }} }}"
        ));
    }
    for (i, b) in ask.bases.iter().take(MAX_BASES).enumerate() {
        decl.push(format!("$ho{i}: String!, $hr{i}: String!, $hb{i}: String!"));
        vars.insert(format!("ho{i}"), json!(b.owner));
        vars.insert(format!("hr{i}"), json!(b.name));
        vars.insert(format!("hb{i}"), json!(format!("refs/heads/{}", b.branch)));
        fields.push(format!(
            "h{i}: repository(owner: $ho{i}, name: $hr{i}) {{ ref(qualifiedName: $hb{i}) {{ target {{ ... on Commit {{ history(first: {HISTORY_FIRST}) {{ nodes {{ oid message }} }} }} }} }} }}"
        ));
    }
    fields.push("rateLimit { cost remaining }".to_string());
    let head = if decl.is_empty() {
        "query".to_string()
    } else {
        format!("query({})", decl.join(", "))
    };
    let mut query = format!("{head} {{ {} }} {BASE}", fields.join(" "));
    if search {
        query.push(' ');
        query.push_str(BRIEF);
    }
    if !ask.prs.is_empty() {
        query.push(' ');
        query.push_str(FULL);
    }
    json!({"query": query, "variables": Value::Object(vars)})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_travel_as_variables_never_in_the_query_text() {
        let ask = Ask {
            account: "example-user".into(),
            owners: vec!["example-org".into(), "other-org".into()],
            search: true,
            prs: vec![PrRef::new("example-org/app", 12).unwrap()],
            bases: vec![BaseRef::of(
                &PrRef::new("example-org/docs", 3).unwrap(),
                "main",
            )],
        };
        let body = request(&ask);
        let q = body["query"].as_str().unwrap();
        assert!(
            !q.contains("example-org") && !q.contains("example-user"),
            "{q}"
        );
        assert!(q.contains("p0: repository(owner: $o0, name: $r0)"), "{q}");
        assert!(
            q.contains("fragment brief") && q.contains("fragment full"),
            "{q}"
        );
        // Only an item PR is read with its files and labels, as many as the constants say.
        let full = &q[q.find("fragment full").unwrap()..];
        assert!(
            full.contains(&format!("files(first: {FILES_FIRST}) {{ totalCount"))
                && full.contains(&format!("labels(first: {LABELS_FIRST})")),
            "{q}"
        );
        // And with who made its latest commits, and the checks of its base branch's head.
        assert!(
            full.contains(&format!("made: commits(last: {COMMITS_LAST})"))
                && full.contains("committer { name user { login } }")
                && full.contains("baseRef { target { ... on Commit { oid statusCheckRollup"),
            "{q}"
        );
        assert!(
            !q[..q.find("fragment full").unwrap()].contains("files("),
            "{q}"
        );
        let v = &body["variables"];
        assert_eq!(
            v["q"],
            "is:pr is:open archived:false author:example-user user:example-org user:other-org"
        );
        assert_eq!(
            (v["o0"].as_str(), v["r0"].as_str()),
            (Some("example-org"), Some("app"))
        );
        assert_eq!(v["n0"], 12);
        // A base branch's newest commits, by variables too.
        assert!(
            q.contains("h0: repository(owner: $ho0, name: $hr0) { ref(qualifiedName: $hb0)")
                && q.contains(&format!(
                    "history(first: {HISTORY_FIRST}) {{ nodes {{ oid message }} }}"
                )),
            "{q}"
        );
        assert_eq!(
            (v["ho0"].as_str(), v["hr0"].as_str(), v["hb0"].as_str()),
            (Some("example-org"), Some("docs"), Some("refs/heads/main"))
        );
    }

    #[test]
    fn a_refresh_of_one_pr_runs_no_search_and_at_most_the_cap_is_read() {
        let prs: Vec<PrRef> = (1..=MAX_ITEM_PRS as i64 + 5)
            .map(|n| PrRef::new("example-org/app", n).unwrap())
            .collect();
        let body = request(&Ask {
            account: "example-user".into(),
            owners: vec!["example-org".into()],
            search: false,
            prs,
            bases: Vec::new(),
        });
        let q = body["query"].as_str().unwrap();
        assert!(
            !q.contains("search(") && !q.contains("fragment brief"),
            "{q}"
        );
        assert!(q.contains(&format!("p{}:", MAX_ITEM_PRS - 1)));
        assert!(!q.contains(&format!("p{}:", MAX_ITEM_PRS)));
    }

    #[test]
    fn pr_refs_round_trip_through_their_subject() {
        let p = PrRef::new("example-org/app", 7).unwrap();
        assert_eq!(p.subject(), "pr:example-org/app#7");
        assert_eq!(PrRef::from_subject(&p.subject()), Some(p));
        for bad in ["app", "example-org/", "/app", "a/b/c"] {
            assert!(PrRef::new(bad, 1).is_none(), "{bad}");
        }
        assert!(PrRef::new("example-org/app", 0).is_none());
    }
}

//! The intake's calls (data.md section 10c): the search for the open issues that carry the
//! profile's label in the owners it reads, the read of one issue, and the intake's one write,
//! a comment that holds herd's status line.
//!
//! Pure builders and readers, like [`crate::merge`]: herdd sends them through
//! [`crate::GitHub`]. Values travel as variables, never in the query text.

use serde_json::{json, Value};

/// Issues the search reads a page.
pub const PAGE: u32 = 50;

/// The labels herd reads of an issue.
pub const LABELS_FIRST: u32 = 50;

/// The label events herd reads of an issue, newest last: who put each label on, and when.
pub const LABEL_EVENTS_LAST: u32 = 100;

/// One time a label was put on an issue (GitHub's `LabeledEvent`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelEvent {
    /// The label's name.
    pub label: String,
    /// The login of the account that put it on; None when GitHub names none (a deleted
    /// account).
    pub actor: Option<String>,
    /// When, as GitHub writes it (ISO 8601, UTC).
    pub at: String,
}

/// One issue as herd reads it. Its title and body are whatever anyone who can write on the
/// issue wrote there: herd treats them as untrusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    /// GitHub's node id, which a comment names.
    pub id: String,
    /// `owner/name`.
    pub repo: String,
    /// Its number.
    pub number: i64,
    /// Its title.
    pub title: String,
    /// Its body, Markdown as written.
    pub body: String,
    /// Its page.
    pub url: String,
    /// Open (else closed).
    pub open: bool,
    /// Its labels' names, at most [`LABELS_FIRST`].
    pub labels: Vec<String>,
    /// The newest [`LABEL_EVENTS_LAST`] times a label was put on it, oldest first.
    pub label_events: Vec<LabelEvent>,
    /// When its body was last edited (`lastEditedAt`), as GitHub writes it; None: never.
    pub body_edited_at: Option<String>,
    /// When its title was last changed (its newest `RenamedTitleEvent`); None: never.
    pub renamed_at: Option<String>,
}

impl Issue {
    /// `owner/name#number`.
    pub fn reference(&self) -> String {
        format!("{}#{}", self.repo, self.number)
    }

    /// It carries `label` (GitHub compares label names without case).
    pub fn has_label(&self, label: &str) -> bool {
        self.labels.iter().any(|l| l.eq_ignore_ascii_case(label))
    }

    /// The last time `label` was put on the issue, if herd read it.
    pub fn labelled(&self, label: &str) -> Option<&LabelEvent> {
        self.label_events
            .iter()
            .rev()
            .find(|e| e.label.eq_ignore_ascii_case(label))
    }
}

fn fields() -> String {
    format!(
        "id number title body url state lastEditedAt repository {{ nameWithOwner }} \
         labels(first: {LABELS_FIRST}) {{ nodes {{ name }} }} \
         timelineItems(itemTypes: [LABELED_EVENT], last: {LABEL_EVENTS_LAST}) {{ nodes {{ \
         ... on LabeledEvent {{ createdAt actor {{ login }} label {{ name }} }} }} }} \
         renamed: timelineItems(itemTypes: [RENAMED_TITLE_EVENT], last: 1) {{ nodes {{ \
         ... on RenamedTitleEvent {{ createdAt }} }} }}"
    )
}

/// The search string: open issues with `label`, in the owners the profile reads.
pub fn search_string(label: &str, owners: &[String]) -> String {
    let mut q = format!("is:issue is:open archived:false label:\"{label}\"");
    for o in owners {
        q.push_str(" user:");
        q.push_str(o);
    }
    q
}

/// One page of the search: the open issues with `label` in `owners`, after `after`.
pub fn search_request(label: &str, owners: &[String], after: Option<&str>) -> Value {
    let query = format!(
        "query($q: String!, $after: String) {{ search(query: $q, type: ISSUE, first: {PAGE}, \
         after: $after) {{ pageInfo {{ hasNextPage endCursor }} nodes {{ __typename \
         ... on Issue {{ {} }} }} }} }}",
        fields()
    );
    json!({"query": query, "variables": {"q": search_string(label, owners), "after": after}})
}

/// The read of one issue, whatever its state.
pub fn read_request(owner: &str, name: &str, number: i64) -> Value {
    let query = format!(
        "query($o: String!, $r: String!, $n: Int!) {{ repository(owner: $o, name: $r) \
         {{ issue(number: $n) {{ {} }} }} }}",
        fields()
    );
    json!({"query": query, "variables": {"o": owner, "r": name, "n": number}})
}

const COMMENT: &str = "mutation($id: ID!, $body: String!) { addComment(input: \
{subjectId: $id, body: $body}) { commentEdge { node { id } } } }";

/// The intake's one write: a comment with `body` on the issue whose node id is `id`.
pub fn comment_request(id: &str, body: &str) -> Value {
    json!({"query": COMMENT, "variables": {"id": id, "body": body}})
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

/// The first error GitHub listed, else `default`.
fn errors_or(answer: &Value, default: &str) -> String {
    answer
        .pointer("/errors/0/message")
        .and_then(Value::as_str)
        .map(|m| m.lines().next().unwrap_or("").chars().take(200).collect())
        .unwrap_or_else(|| default.to_string())
}

fn issue(n: &Value) -> Option<Issue> {
    let i = Issue {
        id: text(n, "id"),
        repo: n
            .get("repository")
            .map(|r| text(r, "nameWithOwner"))
            .unwrap_or_default(),
        number: n.get("number").and_then(Value::as_i64).unwrap_or(0),
        title: text(n, "title"),
        body: text(n, "body"),
        url: text(n, "url"),
        open: n.get("state").and_then(Value::as_str) == Some("OPEN"),
        labels: n
            .pointer("/labels/nodes")
            .and_then(Value::as_array)
            .map(|ls| {
                ls.iter()
                    .map(|l| text(l, "name"))
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default(),
        label_events: n
            .pointer("/timelineItems/nodes")
            .and_then(Value::as_array)
            .map(|es| {
                es.iter()
                    .filter_map(|e| {
                        let label = e.pointer("/label/name").and_then(Value::as_str)?;
                        Some(LabelEvent {
                            label: label.to_string(),
                            actor: e
                                .pointer("/actor/login")
                                .and_then(Value::as_str)
                                .filter(|l| !l.is_empty())
                                .map(str::to_string),
                            at: text(e, "createdAt"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        body_edited_at: Some(text(n, "lastEditedAt")).filter(|t| !t.is_empty()),
        renamed_at: n
            .pointer("/renamed/nodes")
            .and_then(Value::as_array)
            .and_then(|es| es.iter().rev().find_map(|e| e.get("createdAt")))
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_string),
    };
    (!i.id.is_empty() && !i.repo.is_empty() && i.number > 0).then_some(i)
}

/// One page of the search's answer: its issues (pull requests left out) and the cursor of the
/// next page, if there is one.
pub fn read_search(answer: &Value) -> Result<(Vec<Issue>, Option<String>), String> {
    let s = answer
        .pointer("/data/search")
        .filter(|s| s.is_object())
        .ok_or_else(|| errors_or(answer, "GitHub returned no search"))?;
    let page = s
        .get("nodes")
        .and_then(Value::as_array)
        .map(|ns| {
            ns.iter()
                .filter(|n| n.get("__typename").and_then(Value::as_str) == Some("Issue"))
                .filter_map(issue)
                .collect()
        })
        .unwrap_or_default();
    let info = s.get("pageInfo");
    let more = info
        .and_then(|p| p.get("hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let next = info
        .and_then(|p| p.get("endCursor"))
        .and_then(Value::as_str)
        .filter(|_| more)
        .map(str::to_string);
    Ok((page, next))
}

/// The answer of [`read_request`]: the issue, or None when GitHub has no such repository or
/// issue for the account (deleted, moved, or out of its reach).
pub fn read_issue(answer: &Value) -> Result<Option<Issue>, String> {
    let Some(data) = answer.get("data").filter(|d| d.is_object()) else {
        return Err(errors_or(answer, "GitHub's answer has no data"));
    };
    match data.get("repository") {
        Some(r) if r.is_object() => Ok(r.get("issue").and_then(issue)),
        Some(_) => Ok(None),
        None => Err(errors_or(answer, "GitHub returned no repository")),
    }
}

/// The answer of [`comment_request`]: Ok once GitHub has the comment.
pub fn read_comment(answer: &Value) -> Result<(), String> {
    match answer.pointer("/data/addComment/commentEdge/node/id") {
        Some(Value::String(_)) => Ok(()),
        _ => Err(errors_or(answer, "GitHub did not take the comment")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(n: i64, kind: &str) -> Value {
        json!({"__typename": kind, "id": format!("I_{n}"), "number": n, "title": "T",
               "body": "B", "url": format!("https://github.com/example-org/app/issues/{n}"),
               "state": "OPEN", "repository": {"nameWithOwner": "example-org/app"},
               "labels": {"nodes": [{"name": "Herd"}]},
               "timelineItems": {"nodes": [
                   {"createdAt": "2026-01-01T00:00:00Z", "actor": {"login": "stranger"},
                    "label": {"name": "herd"}},
                   {"createdAt": "2026-01-02T00:00:00Z", "actor": {"login": "example-user"},
                    "label": {"name": "bug"}},
                   {"createdAt": "2026-01-03T00:00:00Z", "actor": {"login": "example-user"},
                    "label": {"name": "Herd"}},
                   {"createdAt": "2026-01-04T00:00:00Z", "actor": null,
                    "label": {"name": "other"}},
                   {}]}})
    }

    /// Who put the label on last is the newest event of that label, whatever its case; an
    /// event with no account says so.
    #[test]
    fn the_newest_label_event_says_who_handed_the_issue_over() {
        let i = issue(&node(1, "Issue")).unwrap();
        assert_eq!(i.label_events.len(), 4);
        let e = i.labelled("herd").unwrap();
        assert_eq!(
            (e.actor.as_deref(), e.at.as_str()),
            (Some("example-user"), "2026-01-03T00:00:00Z")
        );
        assert_eq!(i.labelled("other").unwrap().actor, None);
        assert!(i.labelled("none").is_none());
        // Never edited: no edit time. An edit of the body and a rename of the title each have
        // theirs.
        assert_eq!((i.body_edited_at, i.renamed_at), (None, None));
        let mut n = node(2, "Issue");
        n["lastEditedAt"] = json!("2026-01-05T00:00:00Z");
        n["renamed"] = json!({"nodes": [{"createdAt": "2026-01-06T00:00:00Z"}]});
        let e = issue(&n).unwrap();
        assert_eq!(e.body_edited_at.as_deref(), Some("2026-01-05T00:00:00Z"));
        assert_eq!(e.renamed_at.as_deref(), Some("2026-01-06T00:00:00Z"));
        let q = search_request("herd", &[], None)["query"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            q.contains("LabeledEvent") && q.contains("actor { login }"),
            "{q}"
        );
        assert!(
            q.contains("lastEditedAt") && q.contains("... on RenamedTitleEvent { createdAt }"),
            "{q}"
        );
    }

    #[test]
    fn values_go_as_variables_and_the_search_names_label_and_owners() {
        let owners = vec!["example-org".to_string(), "other".to_string()];
        let r = search_request("needs herd", &owners, Some("c1"));
        assert_eq!(
            r["variables"]["q"],
            "is:issue is:open archived:false label:\"needs herd\" user:example-org user:other"
        );
        assert_eq!(r["variables"]["after"], "c1");
        let q = r["query"].as_str().unwrap();
        assert!(
            !q.contains("needs herd") && !q.contains("example-org"),
            "{q}"
        );
        let c = comment_request("I_1", "Done.");
        assert_eq!(c["variables"], json!({"id": "I_1", "body": "Done."}));
        assert!(c["query"].as_str().unwrap().starts_with("mutation"));
        let rd = read_request("example-org", "app", 12);
        assert_eq!(
            rd["variables"],
            json!({"o": "example-org", "r": "app", "n": 12})
        );
    }

    #[test]
    fn the_search_keeps_issues_only_and_follows_pages() {
        let a = json!({"data": {"search": {"pageInfo": {"hasNextPage": true, "endCursor": "x"},
            "nodes": [node(1, "Issue"), node(2, "PullRequest"), {}]}}});
        let (page, next) = read_search(&a).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].reference(), "example-org/app#1");
        assert!(page[0].open && page[0].has_label("herd"));
        assert_eq!(next.as_deref(), Some("x"));
        let last = json!({"data": {"search": {"pageInfo": {"hasNextPage": false,
            "endCursor": "y"}, "nodes": []}}});
        assert_eq!(read_search(&last).unwrap().1, None);
        let e = json!({"data": null, "errors": [{"message": "Bad credentials"}]});
        assert_eq!(read_search(&e).unwrap_err(), "Bad credentials");
    }

    #[test]
    fn a_missing_repository_or_issue_is_none_and_no_data_is_an_error() {
        let gone = json!({"data": {"repository": null},
            "errors": [{"type": "NOT_FOUND", "message": "Could not resolve"}]});
        assert_eq!(read_issue(&gone).unwrap(), None);
        let no_issue = json!({"data": {"repository": {"issue": null}}});
        assert_eq!(read_issue(&no_issue).unwrap(), None);
        let mut closed = node(3, "Issue");
        closed["state"] = json!("CLOSED");
        let i = read_issue(&json!({"data": {"repository": {"issue": closed}}}))
            .unwrap()
            .unwrap();
        assert!(!i.open);
        assert!(read_issue(&json!({"errors": [{"message": "x"}]})).is_err());
        assert!(read_comment(&json!({"data": {"addComment": {"commentEdge":
            {"node": {"id": "IC_1"}}}}}))
        .is_ok());
        assert_eq!(
            read_comment(&json!({"data": {"addComment": null},
                "errors": [{"message": "Could not resolve to a node"}]}))
            .unwrap_err(),
            "Could not resolve to a node"
        );
    }
}

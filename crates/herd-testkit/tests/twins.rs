//! The twins answer what herd sends the way the real services do, refusals included. The
//! GitHub twin is driven through herd's own `gh` client and query builders and read back with
//! herd's own readers, so a twin that drifts from what herd sends fails here first.

use herd_forge::issues;
use herd_forge::merge::{self, Method};
use herd_forge::query::{self, Ask, PrRef};
use herd_forge::{ForgeErrorKind, GhCli, GitHub, Rules};
use herd_testkit::*;
use serde_json::{json, Value};

fn post(url: &str, path: &str, headers: &[(&str, &str)], body: &Value) -> HttpResponse {
    let addr: std::net::SocketAddr = url
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let host = addr.to_string();
    let mut h = vec![
        ("Host", host.as_str()),
        ("Content-Type", "application/json"),
    ];
    h.extend_from_slice(headers);
    http_request(addr, "POST", path, &h, body.to_string().as_bytes()).unwrap()
}

// ----------------------------------------------------------------------- Linear

fn gql(linear: &LinearTwin, auth: &str, query: &str, vars: Value) -> (u16, Value) {
    let r = post(
        &linear.url(),
        "/graphql",
        &[("Authorization", auth)],
        &json!({"query": query, "variables": vars}),
    );
    (r.status, r.json().unwrap_or(Value::Null))
}

const ISSUES: &str = "query HerdIssues($team: String!, $after: String) { … }";

/// Catches a twin that answers without the token, or lists an issue herd must not take: one
/// of another team, one not delegated, one completed.
#[test]
fn linear_lists_only_open_issues_delegated_to_the_agent_and_wants_the_token() {
    let linear = LinearTwin::start("tok-1");
    for n in 1..=3 {
        linear.delegate(n, &format!("Issue {n}"));
    }
    linear.set(2, "completed", true);
    linear.set(3, "started", false);
    let (st, v) = gql(&linear, "Bearer nope", ISSUES, json!({"team": "EX"}));
    assert_eq!(st, 401, "{v}");
    let (st, v) = gql(&linear, "Bearer tok-1", ISSUES, json!({"team": "EX"}));
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["data"]["viewer"]["id"], LinearTwin::AGENT_ID);
    let ids: Vec<&str> = v["data"]["issues"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["identifier"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["EX-1"]);
    // An issue with no description has `null`, as Linear gives it; one written has its text.
    assert_eq!(v["data"]["issues"]["nodes"][0]["description"], Value::Null);
    linear.describe(1, "## Done when\n- it works\n");
    let (_, v) = gql(&linear, "Bearer tok-1", ISSUES, json!({"team": "EX"}));
    assert_eq!(
        v["data"]["issues"]["nodes"][0]["description"],
        "## Done when\n- it works\n"
    );
    let (_, other) = gql(&linear, "Bearer tok-1", ISSUES, json!({"team": "OT"}));
    assert_eq!(other["data"]["issues"]["nodes"], json!([]));
    // Every request is kept, the refused one too.
    let calls = linear.calls("HerdIssues");
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].auth, "Bearer nope");

    // Pages of 50, as Linear gives them.
    for n in 10..70 {
        linear.delegate(n, "many");
    }
    let (_, p1) = gql(&linear, "Bearer tok-1", ISSUES, json!({"team": "EX"}));
    assert_eq!(p1["data"]["issues"]["nodes"].as_array().unwrap().len(), 50);
    assert_eq!(p1["data"]["issues"]["pageInfo"]["hasNextPage"], true);
    let after = p1["data"]["issues"]["pageInfo"]["endCursor"].clone();
    let (_, p2) = gql(
        &linear,
        "Bearer tok-1",
        ISSUES,
        json!({"team": "EX", "after": after}),
    );
    assert_eq!(p2["data"]["issues"]["nodes"].as_array().unwrap().len(), 11);
    assert_eq!(p2["data"]["issues"]["pageInfo"]["hasNextPage"], false);
}

/// Catches a twin that takes an activity or a plan Linear would refuse, or shows herd's own
/// activities back to it as prompts.
#[test]
fn linear_keeps_activities_and_plans_and_refuses_what_linear_would() {
    let linear = LinearTwin::start("lin_api_key");
    linear.delegate(1, "Fix the login page");
    linear.session("sess-1", 1);
    let act = |kind: &str, session: &str| {
        gql(
            &linear,
            "lin_api_key",
            "mutation HerdActivity($input: AgentActivityCreateInput!) { … }",
            json!({"input": {"agentSessionId": session, "content": {"type": kind, "body": "hi"}}}),
        )
        .1
    };
    assert_eq!(
        act("thought", "sess-1")["data"]["agentActivityCreate"]["success"],
        true
    );
    assert!(act("musing", "sess-1")["errors"].is_array());
    assert!(act("thought", "sess-9")["errors"].is_array());
    let plan = |status: &str| {
        gql(
            &linear,
            "lin_api_key",
            "mutation HerdPlan($id: String!, $input: AgentSessionUpdateInput!) { … }",
            json!({"id": "sess-1", "input": {"plan": [{"content": "Start a worker", "status": status}]}}),
        )
        .1
    };
    assert_eq!(
        plan("inProgress")["data"]["agentSessionUpdate"]["success"],
        true
    );
    assert!(plan("doing")["errors"].is_array());
    assert_eq!(
        linear.activities("sess-1"),
        [("thought".to_string(), "hi".to_string())]
    );
    assert_eq!(linear.plans("sess-1"), [["inProgress"]]);
    assert_eq!(
        linear.plan_steps("sess-1")[0][0].0,
        "Start a worker".to_string()
    );

    // The sessions query shows what people sent, never what the agent put there.
    linear.stop("sess-1", "act-1", "owner-1", "owner");
    let (_, v) = gql(
        &linear,
        "lin_api_key",
        "query HerdSessions { … }",
        json!({}),
    );
    let s = &v["data"]["agentSessions"]["nodes"][0];
    assert_eq!(s["issue"]["identifier"], "EX-1");
    assert_eq!(s["appUser"]["id"], LinearTwin::AGENT_ID);
    let prompts = s["activities"]["nodes"].as_array().unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["signal"], "stop");
    assert_eq!(prompts[0]["promptAuthor"]["id"], "owner-1");
    // An issue that left the list still answers the lookup, with its state.
    linear.set(1, "canceled", true);
    let (_, v) = gql(
        &linear,
        "lin_api_key",
        "query HerdLookup($team: String!, $numbers: [Float!]) { … }",
        json!({"team": "EX", "numbers": [1.0, 2.0]}),
    );
    assert_eq!(
        v["data"]["issues"]["nodes"],
        json!([{"identifier": "EX-1", "state": {"type": "canceled"},
                "delegate": {"isMe": true}, "assignee": null}])
    );
}

// ----------------------------------------------------------------------- GitHub

const A: &str = "aaa1111000000000000000000000000000000001";
const B: &str = "bbb2222000000000000000000000000000000002";

fn poll_ask(prs: &[(&str, i64)]) -> Ask {
    Ask {
        account: "example-user".into(),
        owners: vec!["example-org".into()],
        search: true,
        prs: prs
            .iter()
            .map(|(r, n)| PrRef::new(r, *n).unwrap())
            .collect(),
        bases: Vec::new(),
    }
}

/// Catches a `gh` that hands out a token for any account (herd must pass its own explicitly)
/// and a twin that answers a request with no token.
#[test]
fn github_gh_has_a_token_for_its_account_only() {
    let hub = GitHubTwin::start("example-user");
    let gh = GhCli::new(hub.gh());
    let body = query::request(&poll_ask(&[]));
    let e = gh.graphql("github.com", "someone-else", &body).unwrap_err();
    assert_eq!(e.kind, ForgeErrorKind::Auth, "{e}");
    assert!(hub.calls().is_empty(), "nothing reached the twin");
    let v = gh.graphql("github.com", "example-user", &body).unwrap();
    assert_eq!(v["data"]["search"]["nodes"], json!([]));
    let calls = hub.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].account.as_deref(), Some("example-user"));
    assert_eq!(calls[0].host, "github.com");
    let addr: std::net::SocketAddr = hub
        .url()
        .trim_start_matches("http://")
        .trim_end_matches("/graphql")
        .parse()
        .unwrap();
    let host = addr.to_string();
    let r = http_request(
        addr,
        "POST",
        "/graphql",
        &[("Host", &host), ("Authorization", "bearer gho_stolen")],
        body.to_string().as_bytes(),
    )
    .unwrap();
    assert_eq!(r.status, 401);
    assert_eq!(hub.calls()[1].account, None);
}

/// Catches a twin whose poll answer herd reads differently from GitHub's: the search holds
/// only the account's open PRs in the owners read, an item PR is read in full, a PR GitHub
/// doesn't have is missing, and checks stay on the commit they ran on after a push.
#[test]
fn github_answers_herds_poll_as_herd_reads_it() {
    let hub = GitHubTwin::start("example-user");
    let gh = GhCli::new(hub.gh());
    hub.open_pr("example-org/app", 12, A);
    hub.edit("example-org/app", 12, |p| {
        p.files = vec!["src/widget.rs".into()];
        p.labels = vec!["risk:low".into()];
        p.threads = vec![Thread {
            id: "T_1".into(),
            resolved: false,
            path: "src/widget.rs".into(),
            line: 3,
            comments: vec![Comment {
                id: "C_1".into(),
                url: "https://github.example/c1".into(),
                author: "reviewer-a".into(),
                bot: false,
                association: "MEMBER".into(),
                created_at: "2026-12-20T09:10:00Z".into(),
            }],
        }];
    });
    hub.report(
        "example-org/app",
        12,
        vec![CheckRun::failed("build").titled("error[E0308]")],
    );
    hub.open_pr("example-org/app", 13, B);
    hub.edit("example-org/app", 13, |p| p.state = "CLOSED".into());
    hub.open_pr("example-org/app", 14, B);
    hub.edit("example-org/app", 14, |p| p.author = "someone-else".into());
    hub.open_pr("other-org/app", 1, B);

    let ask = poll_ask(&[
        ("example-org/app", 12),
        ("example-org/app", 99),
        ("example-org/gone", 1),
    ]);
    let answer = gh
        .graphql("github.com", "example-user", &query::request(&ask))
        .unwrap();
    let read = herd_forge::read(&answer, &ask, &Rules::default());
    let subjects: Vec<String> = read.facts.iter().map(|f| f.pr.subject()).collect();
    assert_eq!(subjects, ["pr:example-org/app#12"], "{answer}");
    assert_eq!(
        read.missing,
        [
            PrRef::new("example-org/app", 99).unwrap(),
            PrRef::new("example-org/gone", 1).unwrap()
        ]
    );
    assert_eq!(read.errors.len(), 2, "{:?}", read.errors);
    assert_eq!(read.cost, Some(1));
    let s = &read.facts[0].snapshot;
    assert_eq!(s["full"], true);
    assert_eq!(s["files"], json!(["src/widget.rs"]));
    assert_eq!(s["labels"], json!(["risk:low"]));
    assert_eq!(s["checks"]["state"], "failure");
    assert_eq!(s["checks"]["failed"], json!(["build"]));
    assert_eq!(s["checks"]["error"], "error[E0308]");
    assert_eq!(s["checks"]["sha"], A);
    assert_eq!(s["threads"]["counted"], json!(["T_1"]));
    assert_eq!(s["tree"], format!("tree-{A}"));

    // A push: the head moves, the checks GitHub reports stay on A.
    hub.push("example-org/app", 12, B);
    let answer = gh
        .graphql("github.com", "example-user", &query::request(&ask))
        .unwrap();
    let s = &herd_forge::read(&answer, &ask, &Rules::default()).facts[0].snapshot;
    assert_eq!(
        (s["head"].as_str(), s["checks"]["sha"].as_str()),
        (Some(B), Some(A))
    );
    // Who made each commit, and the base branch's head with no checks yet.
    assert_eq!(
        s["commits"],
        json!([{"sha": A, "by": "example-user"}, {"sha": B, "by": "example-user"}])
    );
    assert_eq!(s["base_checks"]["state"], "none");

    // Someone else, a bot and an address GitHub knows no account for push; the base goes red.
    hub.edit("example-org/app", 12, |p| {
        p.push_by("c3", Some("other-person"));
        p.push_by("c4", Some("ci-bot[bot]"));
        p.push_by("c5", None);
        p.report_base("ba5e000", vec![CheckRun::failed("test").titled("3 failed")]);
    });
    let answer = gh
        .graphql("github.com", "example-user", &query::request(&ask))
        .unwrap();
    let s = &herd_forge::read(&answer, &ask, &Rules::default()).facts[0].snapshot;
    let by: Vec<&Value> = s["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["by"])
        .collect();
    assert_eq!(
        by,
        [
            &json!("example-user"),
            &json!("example-user"),
            &json!("other-person"),
            &json!("ci-bot[bot]"),
            &Value::Null
        ]
    );
    assert_eq!(
        s["base_checks"],
        json!({"state": "failure", "failed": ["test"], "error": "3 failed", "sha": "ba5e000"})
    );
}

/// Catches a twin that merges what GitHub refuses: another head than the PR's, a method the
/// repository doesn't allow, an add to a queue it doesn't have. Each refusal changes nothing.
#[test]
fn github_merges_only_on_the_head_it_is_named_and_as_the_repository_allows() {
    let hub = GitHubTwin::start("example-user");
    let gh = GhCli::new(hub.gh());
    hub.open_pr("example-org/app", 12, A);
    hub.report("example-org/app", 12, vec![CheckRun::passed("build")]);
    let pr = PrRef::new("example-org/app", 12).unwrap();
    let call = |body: &Value| gh.graphql("github.com", "example-user", body);

    let before = merge::read_before(&call(&merge::read_request(&pr)).unwrap()).unwrap();
    assert_eq!(before.id, hub.node_id("example-org/app", 12));
    assert_eq!(
        (
            before.head.as_str(),
            before.checks,
            before.checks_sha.as_deref()
        ),
        (A, "success", Some(A))
    );
    assert_eq!(before.method(), Ok(Method::Squash));
    assert!(!before.queue);

    // Another head: refused as GitHub refuses it, which herd reads as the head moving.
    let e = merge::written(
        &call(&merge::merge_request(&before.id, B, Method::Squash)).unwrap(),
        "mergePullRequest",
    )
    .unwrap_err();
    assert!(merge::head_moved(&e), "{e}");
    // A method the repository doesn't allow, and a queue it doesn't have.
    let e = merge::written(
        &call(&merge::merge_request(&before.id, A, Method::Merge)).unwrap(),
        "mergePullRequest",
    )
    .unwrap_err();
    assert!(e.contains("not allowed"), "{e}");
    let e = merge::written(
        &call(&merge::enqueue_request(&before.id, A)).unwrap(),
        "enqueuePullRequest",
    )
    .unwrap_err();
    assert!(e.contains("Merge queue"), "{e}");
    assert_eq!(hub.pr("example-org/app", 12).unwrap().state, "OPEN");
    assert_eq!(hub.writes().len(), 3, "every write is kept, refused or not");

    // The head it names: merged.
    let ok = merge::written(
        &call(&merge::merge_request(&before.id, A, Method::Squash)).unwrap(),
        "mergePullRequest",
    )
    .unwrap();
    assert_eq!(ok["pullRequest"]["state"], "MERGED");
    let after = hub.pr("example-org/app", 12).unwrap();
    assert_eq!(after.state, "MERGED");
    let ask = poll_ask(&[("example-org/app", 12)]);
    let answer = call(&query::request(&ask)).unwrap();
    let s = &herd_forge::read(&answer, &ask, &Rules::default()).facts[0].snapshot;
    assert_eq!(
        (s["state"].as_str(), s["merged_sha"].as_str()),
        (Some("merged"), after.merge_commit.as_deref())
    );

    // A repository with a merge queue takes an add on the head, and the PR is in it.
    hub.open_pr("example-org/lib", 3, B);
    hub.repo("example-org/lib", |r| r.merge_queue = true);
    let id = hub.node_id("example-org/lib", 3);
    let ok = merge::written(
        &call(&merge::enqueue_request(&id, B)).unwrap(),
        "enqueuePullRequest",
    )
    .unwrap();
    assert!(ok["mergeQueueEntry"]["id"].is_string(), "{ok}");
    let lib = hub.pr("example-org/lib", 3).unwrap();
    assert!(lib.queued && lib.state == "OPEN");
}

/// The intake's calls, sent and read back with herd's own builders and readers: the search
/// lists open issues with the label in the owners named, page by page, never a pull request;
/// the read finds an issue in any state, or none; a comment lands as the account's, and one
/// GitHub would refuse is refused and kept.
#[test]
fn github_lists_reads_and_comments_on_issues_as_the_intake_asks() {
    let hub = GitHubTwin::start("example-user");
    let gh = GhCli::new(hub.gh());
    let call = |body: &Value| gh.graphql("github.com", "example-user", body).unwrap();
    for n in 1..=55 {
        hub.open_issue(
            "example-org/app",
            n,
            &format!("Issue {n}"),
            "Body",
            &["Herd"],
        );
    }
    hub.open_issue("example-org/app", 60, "Unlabelled", "Body", &["bug"]);
    hub.open_issue("other-org/app", 61, "Elsewhere", "Body", &["herd"]);
    hub.edit_issue("example-org/app", 2, |i| i.state = "CLOSED".into());
    hub.open_pr("example-org/app", 70, A);
    let owners = vec!["example-org".to_string()];
    let (first, next) =
        issues::read_search(&call(&issues::search_request("herd", &owners, None))).unwrap();
    assert_eq!(first.len(), 50);
    let next = next.expect("a second page");
    let (second, last) =
        issues::read_search(&call(&issues::search_request("herd", &owners, Some(&next)))).unwrap();
    assert_eq!(last, None);
    let all: Vec<i64> = first.iter().chain(&second).map(|i| i.number).collect();
    assert_eq!(all.len(), 54, "55 labelled, one of them closed: {all:?}");
    assert!(!all.contains(&2) && !all.contains(&60) && !all.contains(&61) && !all.contains(&70));
    assert!(first[0].open && first[0].has_label("herd"));
    assert_eq!(first[0].reference(), "example-org/app#1");

    let closed = issues::read_issue(&call(&issues::read_request("example-org", "app", 2)))
        .unwrap()
        .unwrap();
    assert!(!closed.open);
    assert_eq!(
        issues::read_issue(&call(&issues::read_request("example-org", "app", 99))).unwrap(),
        None
    );
    assert_eq!(
        issues::read_issue(&call(&issues::read_request("example-org", "gone", 1))).unwrap(),
        None
    );

    let id = &first[0].id;
    issues::read_comment(&call(&issues::comment_request(id, "Done."))).unwrap();
    let e = issues::read_comment(&call(&issues::comment_request(id, " "))).unwrap_err();
    assert!(e.contains("blank"), "{e}");
    let e = issues::read_comment(&call(&issues::comment_request("I_nope", "x"))).unwrap_err();
    assert!(e.contains("Could not resolve"), "{e}");
    assert_eq!(hub.comments("example-org/app", 1), ["Done."]);
    assert_eq!(
        hub.issue("example-org/app", 1).unwrap().comments[0].0,
        "example-user"
    );
    assert_eq!(hub.writes().len(), 3, "every write is kept, refused or not");
}

/// Catches a seeding call that a caller outside Rust (the board's end-to-end run) can't use
/// to put a PR in the shape its checks look for.
#[test]
fn github_takes_a_pr_from_json_for_callers_outside_rust() {
    let hub = GitHubTwin::start("example-user");
    let r = post(
        &hub.url(),
        "/_twin/pr",
        &[],
        &json!({"repo": "example-org/app", "number": 12, "head": A, "mergeable": "CONFLICTING",
                "checks": [{"name": "build", "conclusion": "FAILURE"}]}),
    );
    assert_eq!(r.status, 200);
    let r = post(
        &hub.url(),
        "/_twin/pr",
        &[],
        &json!({"repo": "example-org/app", "number": 13}),
    );
    assert_eq!(r.status, 400, "a new PR needs its head");
    let p = hub.pr("example-org/app", 12).unwrap();
    assert_eq!(p.mergeable, "CONFLICTING");
    assert_eq!(
        p.checks.as_ref().map(|c| (c.on.as_str(), c.state())),
        Some((A, "FAILURE"))
    );
    post(
        &hub.url(),
        "/_twin/pr",
        &[],
        &json!({"repo": "example-org/app", "number": 12, "review": "APPROVED"}),
    );
    assert_eq!(
        hub.pr("example-org/app", 12).unwrap().review.as_deref(),
        Some("APPROVED")
    );
}

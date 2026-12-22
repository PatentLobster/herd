//! Linear intake (profile.md section 2, `[linear]`; data.md section 10b): on the fake herdr
//! with herdd in process, herd-testkit's Linear twin holds the issues delegated to herd's
//! agent user and their agent sessions, and records every request.
//! herd turns each delegated issue into one item, shows its plan and its worker's questions on
//! the issue's agent session, handles an issue that leaves, and takes a stop from Linear
//! through the checks a click on the board passes. The token goes nowhere but the request.

mod common;

use std::path::Path;
use std::time::Duration;

use common::*;
use herd_testkit::{LinearTwin, ProfileBuilder};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);

/// The token the profile's source prints: `printf %s%s` of two halves, so the profile never
/// holds it whole.
const TOKEN: &str = "lin-a34-token-77";

const OWNER_ID: &str = "owner-user-1";

/// A started rig whose approved profile reads team `EX` of `linear` as herd's agent user,
/// with the owner's Linear id, items of kind `task`, and `token` the token source.
async fn rig(linear: &LinearTwin, token: impl FnOnce(ProfileBuilder) -> ProfileBuilder) -> Rig {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        token(
            b.set("policy.toml", "levels.\"session.start\"", "click".into())
                .set("profile.toml", "linear.team", LinearTwin::TEAM.into())
                .set(
                    "profile.toml",
                    "linear.agent",
                    LinearTwin::AGENT_NAME.into(),
                )
                .set("profile.toml", "linear.owner", OWNER_ID.into())
                .set("profile.toml", "linear.kind", "task".into()),
        )
    })
    .await;
    r.linear = herdd::LinearSetup {
        endpoint: linear.url(),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

/// The token source that prints [`TOKEN`].
fn printf_token(b: ProfileBuilder) -> ProfileBuilder {
    b.set(
        "profile.toml",
        "linear.token.argv",
        vec!["/usr/bin/printf", "%s%s", "lin-a34-", "token-77"].into(),
    )
}

async fn item(r: &Rig, id: &str) -> Option<herd_store::model::Item> {
    let id = id.to_string();
    r.d().store().read(move |v| v.item(&id)).await.unwrap()
}

async fn wait_item(r: &Rig, id: &str) -> herd_store::model::Item {
    r.until(&format!("item {id}"), T, || async {
        item(r, id).await.is_some()
    })
    .await;
    item(r, id).await.unwrap()
}

/// Notices of kind `linear`, as their text.
async fn notices(r: &Rig) -> Vec<String> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "linear")
        .map(|p| p["text"].as_str().unwrap_or("").to_string())
        .collect()
}

/// The owner starts a worker on an item from the shell and approves it; returns the worker's
/// session id and pane.
async fn start_worker(r: &mut Rig, item: &str) -> (String, String) {
    let out = r.herd(None, None, &["--json", "spawn", item]).await;
    assert_eq!(out.code, 8, "{out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r.wait_status(&id, &["done", "failed", "unknown"], T).await;
    assert_eq!(c.status.as_str(), "done", "worker start: {c:?}");
    let sid = c.session_id.clone().unwrap();
    let pane = r.session(&sid).await.pane_id.unwrap();
    r.until("worker resting", T, || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    (sid, pane)
}

/// Every file under `dir`, recursively.
fn files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else {
            out.push(p);
        }
    }
}

fn holds(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a34_a_delegated_issue_is_one_item_and_its_session_shows_herds_plan_and_questions() {
    let linear = LinearTwin::start(TOKEN);
    linear.delegate(1, "Fix the login page");
    linear.session("sess-1", 1);
    let mut r = rig(&linear, printf_token).await;

    // The issue is one item of plan `linear`, keyed and ticketed by its identifier.
    let i = wait_item(&r, "linear/EX-1").await;
    assert_eq!(i.title, "Fix the login page");
    assert_eq!(i.ticket.as_deref(), Some("EX-1"));
    assert_eq!(i.state.as_str(), "todo");
    assert_eq!(
        i.extra.to_value()["linear_url"],
        "https://linear.app/example-org/issue/EX-1"
    );
    // Its session hears that herd took it, then herd's plan.
    r.until("the first thought and plan", T, || async {
        !linear.plans("sess-1").is_empty()
    })
    .await;
    let acts = linear.activities("sess-1");
    assert_eq!(acts[0].0, "thought", "{acts:?}");
    assert!(acts[0].1.contains("linear/EX-1"), "{acts:?}");
    assert_eq!(linear.plans("sess-1")[0], ["pending"; 4]);

    // Polling again makes no second item and posts nothing twice.
    let polls = linear.calls("HerdIssues").len();
    r.until("three more polls", T, || async {
        linear.calls("HerdIssues").len() >= polls + 3
    })
    .await;
    let items = r
        .d()
        .store()
        .read(|v| {
            v.items(&herd_store::model::ItemFilter {
                plan: Some("linear".into()),
                states: vec![],
            })
        })
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(count(&r, "item.created").await, 1);
    assert_eq!(linear.activities("sess-1").len(), 1);
    assert_eq!(linear.plans("sess-1").len(), 1);

    // The owner starts a worker: the plan moves on.
    let (worker, wpane) = start_worker(&mut r, "linear/EX-1").await;
    r.until("the plan of a running item", T, || async {
        linear.plans("sess-1").last().map(|p| p[1].as_str()) == Some("inProgress")
    })
    .await;
    assert_eq!(
        linear.plans("sess-1").last().unwrap(),
        &["completed", "inProgress", "pending", "pending"]
    );

    // The worker asks with `herd ask`: the question is an elicitation, once.
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["ask", "-m", "which database?"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    r.until("the question in Linear", T, || async {
        linear
            .activities("sess-1")
            .iter()
            .any(|(t, _)| t == "elicitation")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let asks: Vec<_> = linear
        .activities("sess-1")
        .into_iter()
        .filter(|(t, _)| t == "elicitation")
        .collect();
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert!(asks[0].1.contains("which database?"), "{asks:?}");
    assert!(asks[0].1.contains("herd's board"), "{asks:?}");
    let posted: Vec<Value> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "linear.posted")
        .map(|e| e.payload.to_value())
        .collect();
    assert!(posted.iter().any(|p| p["activity"] == "elicitation"
        && p["session"] == "sess-1"
        && p["issue"] == "EX-1"));
    assert!(posted.iter().all(|p| p["source"] == "linear"), "{posted:?}");

    // The token is in each request's header and nowhere else: not in a file under HERD_HOME
    // (the database, the logs, the acked profile), an event, the board or `herd events`.
    let calls = linear.all_calls();
    assert!(!calls.is_empty());
    for c in &calls {
        assert_eq!(c.auth, format!("Bearer {TOKEN}"), "{c:?}");
        assert!(!c.vars.to_string().contains(TOKEN));
    }
    let mut all = Vec::new();
    files(&r.home.home.root(), &mut all);
    assert!(all.len() > 5, "{all:?}");
    for f in &all {
        let bytes = std::fs::read(f).unwrap_or_default();
        assert!(!holds(&bytes, TOKEN), "the token is in {}", f.display());
    }
    for e in r.events().await {
        assert!(!e.payload.to_value().to_string().contains(TOKEN), "{e:?}");
    }
    let board = r.rpc("board.get", json!({})).await;
    assert!(!board.to_string().contains(TOKEN));
    let out = r
        .herd(
            None,
            None,
            &["--json", "events", "--all", "--limit", "1000", "--no-ack"],
        )
        .await;
    assert!(out.stdout.contains("linear.posted"), "{out:?}");
    assert!(!out.stdout.contains(TOKEN) && !out.stderr.contains(TOKEN));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a34_an_issue_that_leaves_linear_closes_an_unstarted_item_and_marks_a_started_one() {
    let linear = LinearTwin::start(TOKEN);
    linear.delegate(1, "Started work");
    linear.delegate(2, "Not started");
    let mut r = rig(&linear, printf_token).await;
    wait_item(&r, "linear/EX-1").await;
    wait_item(&r, "linear/EX-2").await;
    let (worker, _) = start_worker(&mut r, "linear/EX-1").await;

    // EX-2 is canceled: its item had not started, so herd closes it and says so.
    linear.set(2, "canceled", true);
    r.until("EX-2 closed", T, || async {
        item(&r, "linear/EX-2").await.unwrap().state.as_str() == "closed"
    })
    .await;
    let x = item(&r, "linear/EX-2").await.unwrap().extra.to_value();
    assert_eq!(x["linear_lost"], "canceled");
    // EX-1 is taken back from the agent: its worker goes on, the item is marked.
    linear.set(1, "started", false);
    r.until("EX-1 marked", T, || async {
        item(&r, "linear/EX-1").await.unwrap().extra.to_value()["linear_lost"] == "undelegated"
    })
    .await;
    assert_eq!(
        item(&r, "linear/EX-1").await.unwrap().state.as_str(),
        "running"
    );
    assert_eq!(r.session(&worker).await.state.as_str(), "live");
    let n = notices(&r).await;
    assert!(
        n.iter()
            .any(|t| t.contains("EX-2 was canceled") && t.contains("herd closed")),
        "{n:?}"
    );
    assert!(
        n.iter()
            .any(|t| t.contains("EX-1 is no longer delegated") && t.contains("goes on")),
        "{n:?}"
    );
    // One notice each, however often herd polls after.
    let polls = linear.calls("HerdIssues").len();
    r.until("more polls", T, || async {
        linear.calls("HerdIssues").len() >= polls + 3
    })
    .await;
    assert_eq!(notices(&r).await.len(), 2);

    // Both come back: the marks go, and the item herd closed is todo again.
    linear.set(2, "unstarted", true);
    linear.set(1, "started", true);
    r.until("EX-2 todo again", T, || async {
        item(&r, "linear/EX-2").await.unwrap().state.as_str() == "todo"
    })
    .await;
    r.until("EX-1 unmarked", T, || async {
        item(&r, "linear/EX-1")
            .await
            .unwrap()
            .extra
            .to_value()
            .get("linear_lost")
            .is_none()
    })
    .await;
    assert!(item(&r, "linear/EX-2")
        .await
        .unwrap()
        .extra
        .to_value()
        .get("linear_lost")
        .is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a34_a_stop_from_linear_goes_through_herds_checks() {
    let linear = LinearTwin::start(TOKEN);
    linear.delegate(1, "Fix the login page");
    linear.session("sess-1", 1);
    let mut r = rig(&linear, printf_token).await;
    wait_item(&r, "linear/EX-1").await;
    let (worker, _) = start_worker(&mut r, "linear/EX-1").await;
    r.until("the running plan", T, || async {
        linear.plans("sess-1").last().map(|p| p[1].as_str()) == Some("inProgress")
    })
    .await;

    // Someone else presses stop: herd refuses it, says so in Linear and to the owner.
    linear.stop("sess-1", "act-1", "someone-2", "someone");
    r.until("the refusal", T, || async {
        linear
            .activities("sess-1")
            .iter()
            .any(|(t, _)| t == "response")
    })
    .await;
    let said = linear.activities("sess-1");
    let resp = &said.iter().find(|(t, _)| t == "response").unwrap().1;
    assert!(resp.contains("herd did not stop"), "{resp}");
    assert_eq!(r.session(&worker).await.state.as_str(), "live");
    let closes = |r: &Rig| {
        let store = r.d().store().clone();
        async move {
            store
                .read(|v| v.commands(&Default::default()))
                .await
                .unwrap()
                .into_iter()
                .filter(|c| c.kind == "session.close")
                .collect::<Vec<_>>()
        }
    };
    assert!(closes(&r).await.is_empty());
    let n = notices(&r).await;
    assert!(
        n.iter()
            .any(|t| t.contains("someone asked herd to stop linear/EX-1")),
        "{n:?}"
    );
    let asked: Vec<Value> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "linear.stop_asked")
        .map(|e| e.payload.to_value())
        .collect();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["owner"], false);
    assert_eq!(asked[0]["by"], "someone-2");
    // Nothing more goes to a session after its stop is answered.
    let posted = linear.activities("sess-1").len() + linear.plans("sess-1").len();

    // The owner presses stop in a new session while herd is paused: the close is the
    // owner's, and waits like any act of the owner while paused.
    assert_eq!(
        r.herd(None, None, &["pause", "--reason", "lunch"])
            .await
            .code,
        0
    );
    linear.session("sess-2", 1);
    linear.stop("sess-2", "act-2", OWNER_ID, "owner");
    r.until("the owner's close", T, || async {
        !closes(&r).await.is_empty()
    })
    .await;
    let c = &closes(&r).await[0];
    assert_eq!(c.status.as_str(), "suggested", "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("paused"), "{c:?}");
    assert_eq!(
        (c.actor_kind.as_str(), c.channel.as_str()),
        ("owner", "web")
    );
    r.until("the answer", T, || async {
        linear
            .activities("sess-2")
            .iter()
            .any(|(t, _)| t == "response")
    })
    .await;
    let resp = linear
        .activities("sess-2")
        .into_iter()
        .find(|(t, _)| t == "response")
        .unwrap()
        .1;
    assert!(resp.contains("waits for the owner"), "{resp}");
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(r.session(&worker).await.state.as_str(), "live");
    assert_eq!(
        linear.activities("sess-1").len() + linear.plans("sess-1").len(),
        posted,
        "nothing more on sess-1"
    );
    // Each stop is answered once.
    assert_eq!(count(&r, "linear.stop_asked").await, 2);
    assert_eq!(closes(&r).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a34_the_owners_stop_closes_the_worker() {
    let linear = LinearTwin::start(TOKEN);
    linear.delegate(1, "Fix the login page");
    linear.session("sess-1", 1);
    let mut r = rig(&linear, printf_token).await;
    wait_item(&r, "linear/EX-1").await;
    let (worker, _) = start_worker(&mut r, "linear/EX-1").await;
    linear.stop("sess-1", "act-1", OWNER_ID, "owner");
    r.until("the worker closed", T, || async {
        r.session(&worker).await.state.as_str() != "live"
    })
    .await;
    r.until("the answer", T, || async {
        linear
            .activities("sess-1")
            .iter()
            .any(|(t, _)| t == "response")
    })
    .await;
    let resp = linear
        .activities("sess-1")
        .into_iter()
        .find(|(t, _)| t == "response")
        .unwrap()
        .1;
    assert!(resp.contains("Stopping"), "{resp}");
    let asked: Vec<Value> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "linear.stop_asked")
        .map(|e| e.payload.to_value())
        .collect();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["owner"], true);
    assert_eq!(asked[0]["closes"][0]["session"], worker.as_str());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a34_a_missing_token_source_reads_nothing_and_says_why() {
    let linear = LinearTwin::start(TOKEN);
    linear.delegate(1, "Fix the login page");
    let r = rig(&linear, |b| {
        b.unset("profile.toml", "linear.token.argv").set(
            "profile.toml",
            "linear.token.env",
            "HERD_A34_NO_SUCH_TOKEN".into(),
        )
    })
    .await;
    r.until("the notice", T, || async { !notices(&r).await.is_empty() })
        .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let n = notices(&r).await;
    assert_eq!(n.len(), 1, "one notice, not one per poll: {n:?}");
    assert_eq!(
        n[0],
        "herd reads nothing from Linear: herdd's environment has no HERD_A34_NO_SUCH_TOKEN, the [linear] token source"
    );
    assert!(
        linear.all_calls().is_empty(),
        "herd asked Linear without a token"
    );
    assert!(item(&r, "linear/EX-1").await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a34_a_token_of_another_user_reads_nothing_more() {
    let linear = LinearTwin::start(TOKEN);
    linear.delegate(1, "Fix the login page");
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    let mut r = Rig::prepared_profile(fake, |b| {
        printf_token(
            b.set("profile.toml", "linear.team", LinearTwin::TEAM.into())
                .set("profile.toml", "linear.agent", "another-agent".into()),
        )
    })
    .await;
    r.linear = herdd::LinearSetup {
        endpoint: linear.url(),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.until("the notice", T, || async { !notices(&r).await.is_empty() })
        .await;
    let n = notices(&r).await;
    assert!(n[0].contains("not the agent user"), "{n:?}");
    assert!(item(&r, "linear/EX-1").await.is_none());
    assert!(linear.calls("HerdSessions").is_empty());
}

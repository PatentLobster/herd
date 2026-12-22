//! Earned promotion (profile.md section 3, "`[grades]`"): herd grades each lane over its last
//! runs and holds the grades to the owner's bar. A switched lane that falls below the bar is
//! set Lit by itself, with one notice. A lane that meets the bar gets one card, and nothing
//! changes until the owner sets its light. A stricter bar applies at once; a looser one waits
//! for the owner. A lane in shadow records what the dark light would have done, and does
//! nothing more. On the fake herdr with herdd in process.
//!
//! The runs are written to the store as a reviewer's `herd verdict` records them (a31 is the
//! story of how a reviewer gives one): a ready item at a head, the reviewer's counted verdict,
//! then the item done.

mod common;

use std::time::{Duration, Instant};

use common::*;
use herd_protocol::{format_ms, FactSource, ItemState, Role, Verdict};
use herd_store::model::{EventDraft, NewItem, NewPlan, NewSession, Origin};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);
const HOUR: i64 = 3_600_000;

/// A bar of three runs, no audit, and two lanes by repository.
const LANES: &str = r#"
[grades]
runs = 3
pass = 60
audit = 0

[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dim = { "nudge.continue" = "click" }
dark = { "nudge.continue" = "auto" }
max_hours = 8

[[lane]]
name = "app"
match = { repo = "example-org/app" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

async fn started(lanes: &str) -> Rig {
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{lanes}")).unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

/// The plan `demo` and a reviewer session; returns the reviewer's id.
async fn reviewer(r: &Rig) -> String {
    r.d()
        .store()
        .write(Origin::owner(), |tx| {
            tx.create_plan(
                NewPlan::new("demo", "Demo plan"),
                EventDraft::new(herd_protocol::EventKind::PlanRegistered),
            )?;
            tx.create_session(NewSession::new("claude", Some(Role::Reviewer)))
        })
        .await
        .unwrap()
        .id
}

/// Finished runs of `repo`, one per verdict: an item of the repository, ready at a head of
/// its own, the reviewer's verdict for that head, then done.
async fn runs(r: &Rig, reviewer: &str, repo: &str, verdicts: &[Verdict]) {
    for v in verdicts {
        let (repo, v, rev) = (repo.to_string(), *v, reviewer.to_string());
        let store = r.d().store();
        let (id, head) = store
            .write(Origin::herdd(), move |tx| {
                let n = tx.items(&Default::default())?.len();
                let key = format!("r{n}");
                let head = format!("{:07x}", 0xabc_0000 + n);
                let mut new = NewItem::new("demo", key.as_str(), herd_protocol::DoneRule::PrMerged);
                new.repo = Some(repo.clone());
                new.branch = Some(key.clone());
                let item = tx.create_item(new)?;
                tx.put_fact(
                    FactSource::Git,
                    &format!("ref:{repo}@{key}"),
                    &head,
                    &json!({"head": head}),
                    EventDraft::new(herd_protocol::EventKind::FactChanged),
                )?;
                tx.transition_item(&item.id, ItemState::Running, "t", Default::default())?;
                tx.transition_item(&item.id, ItemState::Ready, "t", Default::default())?;
                Ok::<_, herd_store::Error>((item.id, head))
            })
            .await
            .unwrap();
        let i = id.clone();
        store
            .write(
                Origin::session(rev, herd_protocol::Channel::Socket),
                move |tx| tx.item_verdict(&i, v, &head, None).map(drop),
            )
            .await
            .unwrap();
        store
            .write(Origin::owner(), move |tx| {
                tx.transition_item(&id, ItemState::Done, "merged", Default::default())
                    .map(drop)
            })
            .await
            .unwrap();
    }
}

/// The owner on the board sets a lane's light for two hours; returns the switch's grant.
async fn switch(r: &mut Rig, id: &str, lane: &str, light: &str) -> String {
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": "lane.switch",
                   "params": {"lights": {lane: light}, "expires_at": until}}),
        )
        .await;
    let c = &v["result"]["command"];
    assert_eq!(c["status"], "done", "{v}");
    c["result"]["lights"][0]["grant"]
        .as_str()
        .unwrap_or_else(|| panic!("{v}"))
        .to_string()
}

/// A lane as policy.show has it.
async fn lane(r: &mut Rig, name: &str) -> Value {
    let shown = r.rpc("policy.show", json!({})).await;
    shown["result"]["lanes"]
        .as_array()
        .unwrap_or_else(|| panic!("{shown}"))
        .iter()
        .find(|l| l["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("no lane {name}: {shown}"))
}

async fn lane_until(r: &mut Rig, name: &str, what: &str, f: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + T;
    loop {
        let l = lane(r, name).await;
        if f(&l) {
            return l;
        }
        assert!(Instant::now() < deadline, "{what}: {l}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The grades notices about `lane`, oldest first.
async fn notices(r: &Rig, lane: &str) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "grades" && p["lane"] == lane)
        .collect()
}

/// Lets the grading loop look several more times.
async fn a_few_looks(r: &Rig) {
    tokio::time::sleep(r.timings.grades_scan * 6).await;
}

/// A lane that meets the bar gets one card and nothing else: it stays Lit, and herd files no
/// switch. The owner sets it dark, and it stays dark. A switched lane that falls below the
/// bar is set Lit by herd with one notice, and a switch the owner sets again is ended again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a36_a_lane_below_the_bar_is_set_lit_and_one_that_meets_it_gets_one_card() {
    let mut r = started(LANES).await;
    let rev = reviewer(&r).await;
    assert_eq!(lane(&mut r, "app").await["grade"]["standing"], "few");
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(
        shown["result"]["grades"],
        json!({"runs": 3, "pass": 60, "false_positives": 5, "overrides": 10, "audit": 0,
               "window": 30})
    );

    // app: three runs, all passed. It meets the bar: one card, and its light stays Lit.
    runs(&r, &rev, "example-org/app", &[Verdict::Merge; 3]).await;
    let app = lane_until(&mut r, "app", "app graded", |l| {
        l["grade"]["standing"] == "meets"
    })
    .await;
    assert_eq!(app["grade"]["runs"], 3, "{app}");
    assert_eq!(app["grade"]["passed"], 3, "{app}");
    assert_eq!(app["grade"]["done"], 3, "{app}");
    let deadline = Instant::now() + T;
    while notices(&r, "app").await.is_empty() {
        assert!(Instant::now() < deadline, "no card for app");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    a_few_looks(&r).await;
    let cards = notices(&r, "app").await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["standing"], "meets");
    assert!(
        cards[0]["text"].as_str().unwrap().starts_with(
            "Lane app has earned a darker light: it meets the bar over its last 3 runs"
        ),
        "{}",
        cards[0]
    );
    assert_eq!(lane(&mut r, "app").await["light"], "lit");
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(
        shown["result"]["grants"],
        json!([]),
        "herd switched nothing"
    );
    // The owner decides: app goes dark and stays dark.
    switch(&mut r, "c_a36_app_dark_0001", "app", "dark").await;
    a_few_looks(&r).await;
    assert_eq!(lane(&mut r, "app").await["light"], "dark");
    assert_eq!(notices(&r, "app").await.len(), 1);

    // docs: the owner sets it dark, then its runs fall below the bar (one of three passed).
    let grant = switch(&mut r, "c_a36_docs_dark_001", "docs", "dark").await;
    runs(
        &r,
        &rev,
        "example-org/docs",
        &[Verdict::Fix, Verdict::Merge, Verdict::Fix],
    )
    .await;
    let docs = lane_until(&mut r, "docs", "docs set Lit", |l| l["light"] == "lit").await;
    assert_eq!(docs["grade"]["standing"], "below", "{docs}");
    a_few_looks(&r).await;
    let told = notices(&r, "docs").await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0]["standing"], "below");
    assert_eq!(told[0]["ended"], json!([grant]));
    assert_eq!(
        told[0]["text"],
        "Lane docs is Lit again: below the bar over its last 3 runs: independent review \
         passed 1 of 3 runs (33%), not more than the 60% the bar asks. herd ended its dark \
         switch, and ends any switch of it while its grades stay below the bar [grades] sets"
    );
    let ended: Vec<Value> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "grant.ended")
        .map(|e| e.payload.to_value())
        .collect();
    assert_eq!(ended, [json!({"grant": grant, "why": "demoted"})]);
    // app was not touched.
    assert_eq!(lane(&mut r, "app").await["light"], "dark");

    // The owner switches docs dim while it is still below: herd ends that switch too.
    let again = switch(&mut r, "c_a36_docs_dim_0001", "docs", "dim").await;
    lane_until(&mut r, "docs", "docs Lit again", |l| l["light"] == "lit").await;
    a_few_looks(&r).await;
    let told = notices(&r, "docs").await;
    assert_eq!(told.len(), 2, "{told:?}");
    assert_eq!(told[1]["ended"], json!([again]));
    r.shutdown().await;
}

/// A stricter bar applies at once and can set a lane Lit; a looser one waits for the owner's
/// approval, and the stricter bar holds until then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a36_a_stricter_bar_applies_at_once_and_a_looser_one_waits() {
    let mut r = started(LANES).await;
    let rev = reviewer(&r).await;
    // Two of three passed: more than 60%, so docs meets the bar, and the owner sets it dark.
    runs(
        &r,
        &rev,
        "example-org/docs",
        &[Verdict::Merge, Verdict::Fix, Verdict::Merge],
    )
    .await;
    lane_until(&mut r, "docs", "docs meets", |l| {
        l["grade"]["standing"] == "meets"
    })
    .await;
    switch(&mut r, "c_a36_docs_dark_002", "docs", "dark").await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    let with = |pass: u32| {
        let t = text.replace("pass = 60", &format!("pass = {pass}"));
        assert_ne!(t, text);
        t
    };
    // 90 is stricter: it applies with nothing to approve, and docs is set Lit.
    std::fs::write(&pfile, with(90)).unwrap();
    let docs = lane_until(&mut r, "docs", "the stricter bar", |l| l["light"] == "lit").await;
    assert_eq!(docs["grade"]["standing"], "below", "{docs}");
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(shown["result"]["pending"], json!([]), "{shown}");
    assert_eq!(shown["result"]["grades"]["pass"], 90);
    // 50 is looser: it waits for the owner, and 90 holds until then.
    std::fs::write(&pfile, with(50)).unwrap();
    let deadline = Instant::now() + T;
    loop {
        let shown = r.rpc("policy.show", json!({})).await;
        if shown["result"]["pending"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
        {
            assert_eq!(shown["result"]["grades"]["pass"], 90, "{shown}");
            break;
        }
        assert!(Instant::now() < deadline, "the looser bar does not wait");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    switch(&mut r, "c_a36_docs_dark_003", "docs", "dark").await;
    lane_until(&mut r, "docs", "still below 90", |l| l["light"] == "lit").await;
    // The owner approves: docs meets the looser bar, and a switch stays.
    r.ack_all().await;
    lane_until(&mut r, "docs", "the approved bar", |l| {
        l["grade"]["standing"] == "meets"
    })
    .await;
    switch(&mut r, "c_a36_docs_dark_004", "docs", "dark").await;
    a_few_looks(&r).await;
    assert_eq!(lane(&mut r, "docs").await["light"], "dark");
    r.shutdown().await;
}

/// The lane of task items in shadow: dark would start its items at `auto`.
const SHADOW: &str = r#"
[[lane]]
name = "tasks"
match = { kind = "task" }
dark = { "session.start" = "auto" }
max_hours = 8
shadow = true
"#;

/// A lane in shadow: a planner's spawn waits for the owner as it always did, and its trace
/// records that dark would have run it. Nothing starts. The lane's summary counts what dark
/// would have run and what the owner did with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a36_shadow_records_what_dark_would_do_and_never_acts() {
    let mut r = started(SHADOW).await;
    let (planner, pane) = r.planner().await;
    let sessions = r.sessions().await.len();
    let id = r.spawn_3b(&planner, &pane).await;
    let c = r.command(&id).await;
    assert_eq!(
        (c.status.as_str(), c.level.as_deref()),
        ("suggested", Some("click"))
    );
    let trace = c.trace.as_ref().unwrap().to_value();
    let shadow: Vec<&Value> = trace
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["layer"] == "shadow")
        .collect();
    assert_eq!(
        shadow,
        [
            &json!({"layer": "shadow", "lane": "tasks", "light": "dark", "level": "auto",
                 "run": true})
        ],
        "{trace}"
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(r.command(&id).await.status.as_str(), "suggested");
    assert_eq!(r.sessions().await.len(), sessions, "nothing started");
    let tasks = lane(&mut r, "tasks").await;
    assert_eq!(tasks["light"], "lit");
    assert_eq!(
        tasks["shadow"],
        json!({"would_run": 1, "approved": 0, "dismissed": 0, "waiting": 1})
    );
    // The owner says no: the summary counts it.
    let v = r.rpc("cmd.dismiss", json!({"id": id})).await;
    assert!(v.get("result").is_some(), "{v}");
    let tasks = lane(&mut r, "tasks").await;
    assert_eq!(
        tasks["shadow"],
        json!({"would_run": 1, "approved": 0, "dismissed": 1, "waiting": 0})
    );
    r.shutdown().await;
}

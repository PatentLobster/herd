//! A revert counts against a lane's grades, and herd's card that a lane meets the bar carries
//! the owner's step to set the light it earned (profile.md section 3, "`[grades]`"). The pull
//! requests come from herd-testkit's GitHub twin, through its `gh`: herd reads each merge,
//! finishes the item, and later reads the base branch's newest commits, where a revert of a
//! run's pull request is one more false positive of its lane. The card's step is the same
//! `lane.switch` as `herd lane docs dark --until HH:MM`, and runs only on the owner's click.
//! On the fake herdr with herdd in process.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_protocol::{format_ms, FactSource, ItemState, Role, Verdict};
use herd_store::model::{EventDraft, NewItem, NewPlan, NewSession, Origin};
use herd_testkit::GitHubTwin;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(20);
const HOUR: i64 = 3_600_000;
const DOCS: &str = "example-org/docs";

/// A bar of three runs, no audit, and one lane for the docs repository.
const LANES: &str = r#"
[grades]
runs = 3
pass = 60
audit = 0

[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

/// The merge commit of `docs#n` in the twin.
fn merge_sha(n: i64) -> String {
    format!("e{n:039x}")
}

/// A started rig whose forge reads `hub`, with the plan `demo` and a reviewer session;
/// returns the rig and the reviewer's id.
async fn started(hub: &GitHubTwin) -> (Rig, String) {
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{LANES}")).unwrap();
    r.forge = herdd::ForgeSetup {
        client: Some(Arc::new(GhCli::new(hub.gh())) as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let rev = r
        .d()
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
        .id;
    (r, rev)
}

/// A run of `docs#n`: the pull request is open in the twin, its item is ready, herd reads
/// the PR's head and the reviewer gives `merge` for it, then the PR merges into `main` and
/// herd, reading it, finishes the item. Returns the item's id.
async fn merged_run(r: &Rig, hub: &GitHubTwin, rev: &str, n: i64) -> String {
    let head = format!("{:040x}", 0xd0c0 + n);
    hub.open_pr(DOCS, n, &head);
    hub.edit(DOCS, n, |p| p.title = format!("Docs {n}"));
    let store = r.d().store();
    let id = store
        .write(Origin::herdd(), move |tx| {
            let key = format!("d{n}");
            let mut new = NewItem::new("demo", key.as_str(), herd_protocol::DoneRule::PrMerged);
            new.repo = Some(DOCS.into());
            new.branch = Some(key.clone());
            new.pr_number = Some(n);
            let item = tx.create_item(new)?;
            tx.transition_item(&item.id, ItemState::Running, "t", Default::default())?;
            tx.transition_item(&item.id, ItemState::Ready, "t", Default::default())?;
            Ok::<_, herd_store::Error>(item.id)
        })
        .await
        .unwrap();
    // A verdict counts for the head herd read.
    let subject = format!("pr:{DOCS}#{n}");
    r.until(&format!("herd reads {subject}"), T, || async {
        let s = subject.clone();
        let fact = r.d().store().read(move |v| v.fact(FactSource::Forge, &s));
        fact.await.unwrap().is_some_and(|f| f.head == head)
    })
    .await;
    let (i, rev) = (id.clone(), rev.to_string());
    store
        .write(
            Origin::session(rev, herd_protocol::Channel::Socket),
            move |tx| tx.item_verdict(&i, Verdict::Merge, &head, None).map(drop),
        )
        .await
        .unwrap();
    let sha = merge_sha(n);
    hub.edit(DOCS, n, |p| {
        p.state = "MERGED".into();
        p.merge_commit = Some(sha.clone());
    });
    hub.commit(DOCS, "main", &sha, &format!("Docs {n} (#{n})"));
    let i = id.clone();
    r.until(&format!("herd finishes {id}"), T, || async {
        let item = r.d().store().read({
            let i = i.clone();
            move |v| v.item(&i)
        });
        item.await
            .unwrap()
            .is_some_and(|it| it.state == ItemState::Done)
    })
    .await;
    id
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
    let deadline = std::time::Instant::now() + T;
    loop {
        let l = lane(r, name).await;
        if f(&l) {
            return l;
        }
        assert!(std::time::Instant::now() < deadline, "{what}: {l}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The notices of `kind`, oldest first.
async fn notices(r: &Rig, kind: &str) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| {
            let mut p = e.payload.to_value();
            p["item"] = json!(e.item_id);
            p
        })
        .filter(|p| p["kind"] == kind)
        .collect()
}

/// Lets the forge and the grades look several more times.
async fn a_few_looks(r: &Rig) {
    tokio::time::sleep(r.timings.grades_scan * 6 + Duration::from_secs(1)).await;
}

/// docs meets the bar: herd's card names the light it earned, and the board's row of it
/// carries the step. herd sets nothing. The owner's click runs the step, as `herd lane docs
/// dark --until HH:MM` would, and docs is dark. Then a commit on `main` reverts one of the
/// runs' pull requests: herd counts it once, as a false positive, docs falls below the bar,
/// and herd ends the switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a53_a_revert_counts_against_the_lane_and_the_card_offers_the_owners_step() {
    let hub = GitHubTwin::start("example-user");
    let (mut r, rev) = started(&hub).await;
    let mut ids = Vec::new();
    for n in 1..=3 {
        ids.push(merged_run(&r, &hub, &rev, n).await);
    }
    let docs = lane_until(&mut r, "docs", "docs graded", |l| {
        l["grade"]["standing"] == "meets"
    })
    .await;
    assert_eq!(docs["grade"]["reverts"], 0, "{docs}");

    // The card names the light, and the board's row carries it for the button.
    r.until("the card that docs meets the bar", T, || async {
        !notices(&r, "grades").await.is_empty()
    })
    .await;
    let card = &notices(&r, "grades").await[0];
    assert_eq!(card["standing"], "meets");
    assert_eq!(card["light"], "dark");
    assert!(
        card["text"]
            .as_str()
            .unwrap()
            .ends_with("set its light with the button here, under Settings, Autopilot, Lanes, or with herd lane docs dark --until HH:MM"),
        "{card}"
    );
    let board = r.rpc("board.get", json!({})).await;
    let row = board["result"]["sections"]["notices"]
        .as_array()
        .unwrap_or_else(|| panic!("{board}"))
        .iter()
        .find(|n| n["promote"].is_object())
        .cloned()
        .unwrap_or_else(|| panic!("no row with the step: {board}"));
    assert_eq!(row["promote"], json!({"lane": "docs", "light": "dark"}));
    // herd itself set nothing and filed nothing.
    a_few_looks(&r).await;
    assert_eq!(lane(&mut r, "docs").await["light"], "lit");
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(
        shown["result"]["grants"],
        json!([]),
        "herd switched nothing"
    );
    let filed = r
        .d()
        .store()
        .read(|v| v.commands(&Default::default()))
        .await
        .unwrap();
    assert!(
        filed.iter().all(|c| c.kind != "lane.switch"),
        "herd filed a switch: {filed:?}"
    );

    // The owner's click: the button's lane.switch, on the board.
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a53_promote_docs", "kind": "lane.switch",
                   "params": {"lights": {"docs": "dark"}, "expires_at": until}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let grant = v["result"]["command"]["result"]["lights"][0]["grant"].clone();
    assert_eq!(lane(&mut r, "docs").await["light"], "dark");

    // A commit on main reverts docs#2, as `git revert` writes it, and an unrelated one
    // follows it.
    hub.commit(
        DOCS,
        "main",
        &format!("bad{:037x}", 1),
        &format!(
            "Revert \"Docs 2 (#2)\"\n\nThis reverts commit {}.\n",
            merge_sha(2)
        ),
    );
    hub.commit(DOCS, "main", &format!("{:040x}", 0xf00), "Docs 4 (#4)");
    r.until("herd counts the revert", T, || async {
        !notices(&r, "revert").await.is_empty()
    })
    .await;
    let docs = lane_until(&mut r, "docs", "docs set Lit", |l| l["light"] == "lit").await;
    assert_eq!(docs["grade"]["false_positives"], 1, "{docs}");
    assert_eq!(docs["grade"]["reverts"], 1, "{docs}");
    assert_eq!(docs["grade"]["standing"], "below", "{docs}");
    a_few_looks(&r).await;
    let reverts = notices(&r, "revert").await;
    assert_eq!(reverts.len(), 1, "counted once: {reverts:?}");
    assert_eq!(reverts[0]["item"], json!(ids[1]));
    assert_eq!(reverts[0]["lane"], "docs");
    assert_eq!(reverts[0]["pr"], "example-org/docs#2");
    assert_eq!(
        reverts[0]["text"],
        format!(
            "Commit bad0000 on main reverts example-org/docs#2, the pull request of {}. herd \
             counts it against lane docs: the run is a false positive in its grades",
            ids[1]
        )
    );
    let below = notices(&r, "grades").await;
    assert_eq!(below.len(), 2, "{below:?}");
    assert_eq!(below[1]["standing"], "below");
    assert_eq!(below[1]["ended"], json!([grant]));
    assert!(
        below[1]["text"]
            .as_str()
            .unwrap()
            .contains("1 of 3 runs were false positives (33%, 1 reverted), not fewer than 5%"),
        "{}",
        below[1]
    );
    r.shutdown().await;
}

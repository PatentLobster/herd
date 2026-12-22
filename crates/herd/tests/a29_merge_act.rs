//! The merge act in the whole story (profile.md section 3, "`[merge]`"): herd merges an item's
//! pull request, or adds it to the merge queue, only on the head its ready gate passed, and
//! the gate passes only on a head GitHub reported checks for. The pull request comes from
//! herd-testkit's GitHub twin, through its `gh`, and the twin records every write.
//!
//! - The gate reads the PR at once and fails while the checks GitHub reports ran on an older
//!   commit than the head (the stale head); it records the head it passed.
//! - herd files `pr.merge` for that head by itself; at the default level it is a card.
//! - A merge for another head is refused, and so is one whose head moved before it ran:
//!   nothing is written.
//! - Direct: the merge names the head and the method GitHub gives as the default, which the
//!   repository allows; the item is done once the merge is read back.
//! - Queue: nothing until the PR is approved; then, at `auto`, herd adds it to the queue on
//!   the head. A hard stop in play holds `auto` at the click.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_protocol::{DoneRule, ItemState};
use herd_store::model::{NewItem, NewPlan, Origin, TransitionData};
use herd_testkit::{CheckRun, GitHubTwin};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);

const A: &str = "aaa1111000000000000000000000000000000001";
const B: &str = "bbb2222000000000000000000000000000000002";
const C: &str = "ccc3333000000000000000000000000000000003";

const REPO: &str = "example-org/app";

/// GitHub as herd-testkit's twin has it: `example-org/app#12` at A, the checks GitHub
/// reports on A green, changing `src/widget.rs`; the repository allows squash and rebase,
/// squash its default, and has a merge queue.
fn hub() -> GitHubTwin {
    let hub = GitHubTwin::start("example-user");
    hub.repo(REPO, |r| r.merge_queue = true);
    hub.open_pr(REPO, 12, A);
    hub.edit(REPO, 12, |p| p.files = vec!["src/widget.rs".into()]);
    hub.report(REPO, 12, vec![CheckRun::passed("build")]);
    hub
}

/// A rig whose example policy `edit` changes, reading the GitHub twin, started, with the pr
/// item `demo/9` running on `example-org/app#12` with its report filed.
async fn rig(hub: &GitHubTwin, edit: impl FnOnce(String) -> String) -> Rig {
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, edit(text)).unwrap();
    r.forge = herdd::ForgeSetup {
        client: Some(Arc::new(GhCli::new(hub.gh())) as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.d()
        .store()
        .write(Origin::herdd(), |tx| {
            tx.create_plan(
                NewPlan::new("demo", "Demo"),
                herd_store::model::EventDraft::new(herd_protocol::EventKind::PlanRegistered),
            )?;
            let mut n = NewItem::new("demo", "9", DoneRule::PrMerged);
            n.repo = Some("example-org/app".into());
            tx.create_item(n)?;
            tx.set_item(
                "demo/9",
                herd_store::model::ItemPatch {
                    pr_number: Some(Some(12)),
                    ..Default::default()
                },
            )?;
            tx.transition_item(
                "demo/9",
                ItemState::Running,
                "test",
                TransitionData::default(),
            )?;
            tx.file_report("demo/9", "done").map(drop)
        })
        .await
        .unwrap();
    r
}

async fn milestone(r: &mut Rig, id: &str, m: &str) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": "item.milestone", "params": {"milestone": m, "item": "demo/9"}}),
    )
    .await
}

/// The `pr.merge` commands of `demo/9`, oldest first.
async fn merges(r: &Rig) -> Vec<herd_store::model::Command> {
    let mut c = r
        .d()
        .store()
        .read(|v| {
            v.commands(&herd_store::model::CommandFilter {
                item: Some("demo/9".into()),
                kind: Some(herd_protocol::CommandKind::PrMerge),
                ..Default::default()
            })
        })
        .await
        .unwrap();
    c.sort_by_key(|c| c.created_at);
    c
}

async fn item_state(r: &Rig) -> ItemState {
    r.d()
        .store()
        .read(|v| v.item("demo/9"))
        .await
        .unwrap()
        .unwrap()
        .state
}

/// Waits until the forge fact of the PR holds `head`.
async fn fact_at(r: &Rig, head: &str) {
    r.until("the fact holds the head", T, || async {
        r.d()
            .store()
            .read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12"))
            .await
            .unwrap()
            .is_some_and(|f| f.head == head)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a29_the_gate_passes_only_the_head_checks_ran_on_and_a_direct_merge_names_it() {
    let hub = hub();
    let mut r = rig(&hub, |t| {
        format!("{t}\n[merge]\ndirect = [\"example-org/app\"]\n")
    })
    .await;

    // The stale head: the worker pushed B, and GitHub still reports the checks of A. The gate
    // reads the PR at once and says so, naming both.
    hub.push(REPO, 12, B);
    let e = milestone(&mut r, "c_a29_ready_00001", "ready").await;
    assert_eq!(e["error"]["detail"]["reason"], "gate", "{e}");
    assert_eq!(
        e["error"]["detail"]["failed"],
        json!([
            "checks: GitHub has not reported checks on the head bbb2222 yet (the ones it reported ran on aaa1111)"
        ]),
        "{e}"
    );
    assert_eq!(item_state(&r).await, ItemState::Running);
    // The checks of B arrive: the gate passes and records B, which the item now shows.
    hub.report(REPO, 12, vec![CheckRun::passed("build")]);
    let ok = milestone(&mut r, "c_a29_ready_00002", "ready").await;
    let cmd = &ok["result"]["command"];
    assert_eq!(cmd["status"], "done", "{ok}");
    assert_eq!(cmd["result"], json!({"gate": {"head": B}}), "{ok}");
    let got = r.rpc("items.get", json!({"item": "demo/9"})).await;
    assert_eq!(got["result"]["item"]["head_sha"], B, "{got}");

    // herd files the merge of B by itself; at the default level it waits for the click.
    r.until("herd files pr.merge", T, || async {
        !merges(&r).await.is_empty()
    })
    .await;
    let card = merges(&r).await.remove(0);
    assert_eq!(
        (
            card.status.as_str(),
            card.level.as_deref(),
            card.actor_kind.as_str()
        ),
        ("suggested", Some("click"), "herdd"),
        "{card:?}"
    );
    assert_eq!(card.params.to_value()["sha"], B);

    // A merge that names another head is refused, and writes nothing.
    let out = r
        .herd(
            None,
            None,
            &["--json", "merge", "demo/9", "--sha", "ccc3333"],
        )
        .await;
    assert_eq!(json_of(&out)["error"]["detail"]["reason"], "sha", "{out:?}");

    // The head moves to C before the owner clicks: the click is refused, naming both heads,
    // and nothing is written.
    hub.edit(REPO, 12, |p| {
        p.push(C);
        p.report(vec![CheckRun::passed("build")]);
    });
    fact_at(&r, C).await;
    let a = r.rpc("cmd.approve", json!({"id": card.id})).await;
    assert_eq!(a["error"]["detail"]["reason"], "head_moved", "{a}");
    assert!(
        a["error"]["message"]
            .as_str()
            .unwrap()
            .contains("at ccc3333 now, not at bbb2222"),
        "{a}"
    );
    assert!(hub.writes().is_empty(), "{:?}", hub.writes());

    // Back to draft and ready again on C: the card for B is withdrawn, a new one for C comes,
    // and the owner's click merges it, on C, with the method GitHub gives as the default and
    // the repository allows.
    milestone(&mut r, "c_a29_draft_00001", "draft").await;
    let old = card.id.clone();
    r.until("the card for B is withdrawn", T, || async {
        r.command(&old).await.status.as_str() != "suggested"
    })
    .await;
    let ok = milestone(&mut r, "c_a29_ready_00003", "ready").await;
    assert_eq!(ok["result"]["command"]["result"]["gate"]["head"], C, "{ok}");
    r.until("herd files pr.merge for C", T, || async {
        merges(&r)
            .await
            .iter()
            .any(|c| c.params.to_value()["sha"] == C)
    })
    .await;
    let card = merges(&r).await.pop().unwrap();
    assert_eq!(card.status.as_str(), "suggested", "{card:?}");
    r.approve(&card.id).await;
    let c = r
        .wait_status(&card.id, &["refused", "failed", "done", "unknown"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let result = c.result.unwrap().to_value();
    assert_eq!(
        (&result["act"], &result["head"], &result["method"]),
        (&json!("direct"), &json!(C), &json!("squash")),
        "{result}"
    );
    let writes = hub.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(writes[0]["query"]
        .as_str()
        .unwrap()
        .contains("mergePullRequest"));
    assert_eq!(
        writes[0]["variables"],
        json!({"id": hub.node_id(REPO, 12), "sha": C, "method": "SQUASH"})
    );
    // The forge reads the merge back: the item is done.
    r.until("the item is done", T, || async {
        item_state(&r).await == ItemState::Done
    })
    .await;
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a29_a_queue_repo_is_queued_once_approved_and_a_hard_stop_holds_auto_at_the_click() {
    let hub = hub();
    // `pr.merge` at auto: herd's own filing runs without the click.
    let mut r = rig(&hub, |t| {
        let lines: Vec<String> = t
            .lines()
            .map(|l| match l.trim_start().starts_with("\"pr.merge\"") {
                true => "\"pr.merge\" = \"auto\"".to_string(),
                false => l.to_string(),
            })
            .collect();
        format!(
            "{}\n[merge]\nqueue = [\"example-org/app\"]\n",
            lines.join("\n")
        )
    })
    .await;
    let show = r.rpc("policy.show", json!({})).await;
    assert_eq!(show["result"]["levels"]["pr.merge"], "auto", "{show}");

    // The gate passes on A, but the PR has no approval: herd files nothing, and a merge
    // asked for is refused.
    let ok = milestone(&mut r, "c_a29_ready_00011", "ready").await;
    assert_eq!(ok["result"]["command"]["status"], "done", "{ok}");
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    assert!(merges(&r).await.is_empty());
    let out = r.herd(None, None, &["--json", "merge", "demo/9"]).await;
    assert_eq!(
        json_of(&out)["error"]["detail"]["reason"],
        "not_approved",
        "{out:?}"
    );

    // Approved: herd adds it to the merge queue on A by itself, and never merges it.
    hub.approve(REPO, 12);
    r.until("herd files pr.merge", T, || async {
        !merges(&r).await.is_empty()
    })
    .await;
    let id = merges(&r).await.remove(0).id;
    let c = r
        .wait_status(&id, &["refused", "failed", "done", "unknown"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.level.as_deref()),
        ("done", Some("auto")),
        "{c:?}"
    );
    assert_eq!(c.result.unwrap().to_value()["act"], "queue");
    let writes = hub.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(writes[0]["query"]
        .as_str()
        .unwrap()
        .contains("enqueuePullRequest"));
    assert_eq!(
        writes[0]["variables"],
        json!({"id": hub.node_id(REPO, 12), "sha": A})
    );

    // A push to B that touches .github/, a hard stop the example ships: the gate passes on B,
    // and herd's own merge of B stays a card, with the hard stop in its trace.
    milestone(&mut r, "c_a29_draft_00011", "draft").await;
    hub.edit(REPO, 12, |p| {
        p.push(B);
        p.files = vec!["src/widget.rs".into(), ".github/workflows/ci.yml".into()];
        p.report(vec![CheckRun::passed("build")]);
    });
    let ok = milestone(&mut r, "c_a29_ready_00012", "ready").await;
    assert_eq!(ok["result"]["command"]["result"]["gate"]["head"], B, "{ok}");
    r.until("herd files pr.merge for B", T, || async {
        merges(&r)
            .await
            .iter()
            .any(|c| c.params.to_value()["sha"] == B)
    })
    .await;
    let card = merges(&r).await.pop().unwrap();
    assert_eq!(
        (card.status.as_str(), card.level.as_deref()),
        ("suggested", Some("click")),
        "{card:?}"
    );
    let trace = card.trace.unwrap().to_value().to_string();
    assert!(
        trace.contains("changes .github/workflows/ci.yml at bbb2222, a hard stop"),
        "{trace}"
    );
    assert_eq!(hub.writes().len(), 1);
    r.shutdown().await;
}

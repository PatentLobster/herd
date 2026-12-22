//! Two loose ends, in the whole story: what a hold of an item does to its merge (profile.md
//! section 3, "`[merge]`"), and what herd does with the acts it parked once the owner hands a
//! session back (wire.md section 8, "Take over and hand back"). The pull request comes from
//! herd-testkit's GitHub twin, through its `gh`.
//!
//! - A breaker, a band or a `lit.force` stops every merge of the item, the owner's too: herd
//!   withdraws its waiting card, a merge asked for is refused as `held`, and the refusal names
//!   each hold and how to lift it. Once the owner lifts it, herd files the same head again. A
//!   budget hold doesn't stop the owner's merge.
//! - So does a hard stop's hold, also at `auto` once a later head no longer changes the file:
//!   herd merges nothing until the owner clears it.
//! - While the owner holds a session of the item, herd's own merge waits for the click even at
//!   `auto`, and the owner's click merges it.
//! - On the hand back herd looks again at what it parked: a nudge for checks that failed on a
//!   head the pull request has moved past is withdrawn as `head_moved`, and nothing is typed.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_forge::{GhCli, GitHub};
use herd_protocol::{DoneRule, FactSource, HoldSource, ItemState};
use herd_store::model::{Command, CommandFilter, NewItem, NewPlan, Origin, TransitionData};
use herd_testkit::{CheckRun, GitHubTwin};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);

const A: &str = "aaa1111000000000000000000000000000000001";
const B: &str = "bbb2222000000000000000000000000000000002";

const REPO: &str = "example-org/app";

/// GitHub as the twin has it: `example-org/app#12` at A, changing `src/widget.rs`, with the
/// checks GitHub reports on A as `runs`.
fn hub(runs: Vec<CheckRun>) -> GitHubTwin {
    let hub = GitHubTwin::start("example-user");
    hub.open_pr(REPO, 12, A);
    hub.edit(REPO, 12, |p| p.files = vec!["src/widget.rs".into()]);
    hub.report(REPO, 12, runs);
    hub
}

/// The example policy with `[merge]` merging `example-org/app` directly, and `pr.merge` at
/// `auto` when `auto` says so.
fn merge_policy(text: String, auto: bool) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(
            |l| match auto && l.trim_start().starts_with("\"pr.merge\"") {
                true => "\"pr.merge\" = \"auto\"".to_string(),
                false => l.to_string(),
            },
        )
        .collect();
    format!("{}\n[merge]\ndirect = [\"{REPO}\"]\n", lines.join("\n"))
}

/// A prepared rig whose policy `merge_policy` changes and whose forge reads the twin.
async fn forge_rig(hub: &GitHubTwin, auto: bool) -> Rig {
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, merge_policy(text, auto)).unwrap();
    r.worktrees = Some(Arc::new(FolderWorktrees {
        root: r.scratch.path().join("worktrees"),
        calls: Mutex::new(Vec::new()),
    }));
    r.forge = herdd::ForgeSetup {
        client: Some(Arc::new(GhCli::new(hub.gh())) as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r
}

async fn milestone(r: &mut Rig, id: &str, item: &str, m: &str) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": "item.milestone", "params": {"milestone": m, "item": item}}),
    )
    .await
}

/// `cmd.submit` by the owner on the web.
async fn owner_submit(r: &mut Rig, id: &str, kind: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": kind, "params": params}),
    )
    .await
}

/// The commands of `kind` about `item`, oldest first.
async fn of_item(r: &Rig, item: &str, kind: herd_protocol::CommandKind) -> Vec<Command> {
    let filter = CommandFilter {
        item: Some(item.into()),
        kind: Some(kind),
        ..Default::default()
    };
    let mut c = r
        .d()
        .store()
        .read(move |v| v.commands(&filter))
        .await
        .unwrap();
    c.sort_by_key(|c| c.created_at);
    c
}

async fn merges(r: &Rig, item: &str) -> Vec<Command> {
    of_item(r, item, herd_protocol::CommandKind::PrMerge).await
}

/// Waits until herd's own waiting card merges `item` at `sha`, and returns it.
async fn card_for(r: &Rig, item: &str, sha: &str) -> Command {
    r.until("herd files pr.merge", T, || async {
        merges(r, item)
            .await
            .iter()
            .any(|c| c.status.as_str() == "suggested" && c.params.to_value()["sha"] == sha)
    })
    .await;
    merges(r, item)
        .await
        .into_iter()
        .rfind(|c| c.status.as_str() == "suggested")
        .unwrap()
}

/// Waits until herd withdrew the card `id` because a hold stops the merge.
async fn withdrawn_held(r: &Rig, id: &str) {
    r.until("the card is withdrawn as held", T, || async {
        let c = r.command(id).await;
        c.status.as_str() == "dismissed" && c.reason.as_deref() == Some("held")
    })
    .await;
}

async fn item_state(r: &Rig, item: &str) -> ItemState {
    let item = item.to_string();
    r.d()
        .store()
        .read(move |v| v.item(&item))
        .await
        .unwrap()
        .unwrap()
        .state
}

/// The plan `demo` and its pr item `demo/9` on `example-org/app#12`, running, its report
/// filed: no session works on it.
async fn item_9(r: &Rig) {
    r.d()
        .store()
        .write(Origin::herdd(), |tx| {
            tx.create_plan(
                NewPlan::new("demo", "Demo"),
                herd_store::model::EventDraft::new(herd_protocol::EventKind::PlanRegistered),
            )?;
            let mut n = NewItem::new("demo", "9", DoneRule::PrMerged);
            n.repo = Some(REPO.into());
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
}

/// Puts herd's own hold of `source` on `item`.
async fn hold(r: &Rig, item: &str, source: HoldSource, reason: &str) {
    let (item, reason) = (item.to_string(), reason.to_string());
    r.d()
        .store()
        .write(Origin::herdd(), move |tx| {
            tx.hold_lit(&item, source, &Origin::herdd().actor, &reason)
                .map(drop)
        })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a54_a_breaker_a_band_or_a_lit_force_stops_every_merge_and_the_refusal_says_how_to_lift_it()
{
    let hub = hub(vec![CheckRun::passed("build")]);
    let mut r = forge_rig(&hub, false).await;
    item_9(&r).await;
    let ok = milestone(&mut r, "c_a54_ready_00001", "demo/9", "ready").await;
    assert_eq!(ok["result"]["command"]["result"]["gate"]["head"], A, "{ok}");
    let first = card_for(&r, "demo/9", A).await;

    // A breaker trips: herd withdraws its card, and a merge asked for from a shell or the
    // board is refused, naming the hold and how to lift it.
    hold(
        &r,
        "demo/9",
        HoldSource::Breaker,
        "the base branch's checks fail",
    )
    .await;
    withdrawn_held(&r, &first.id).await;
    let out = r.herd(None, None, &["--json", "merge", "demo/9"]).await;
    let e = json_of(&out);
    assert_eq!(e["error"]["detail"]["reason"], "held", "{out:?}");
    assert_eq!(
        e["error"]["message"],
        "item demo/9 is held by a breaker (the base branch's checks fail), so herd merges it \
         for nobody until you lift that hold: clear it on the item's panel, or run herd item \
         lit demo/9 --clear --hold breaker",
        "{e}"
    );
    // The pull request reads past its lane's band too: the refusal names both holds.
    hold(
        &r,
        "demo/9",
        HoldSource::Band,
        "example-org/app#12 is labelled risk:70, above the 50 lane docs takes",
    )
    .await;
    let out = r.herd(None, None, &["--json", "merge", "demo/9"]).await;
    let e = json_of(&out);
    assert_eq!(e["error"]["detail"]["reason"], "held", "{out:?}");
    assert_eq!(
        e["error"]["message"],
        "item demo/9 is held by a breaker (the base branch's checks fail) and its lane's band \
         (example-org/app#12 is labelled risk:70, above the 50 lane docs takes), so herd \
         merges it for nobody until you lift those holds: clear them on the item's panel, or \
         run herd item lit demo/9 --clear --hold breaker --hold band",
        "{e}"
    );
    let v = owner_submit(
        &mut r,
        "c_a54_merge_00001",
        "pr.merge",
        json!({"item": "demo/9"}),
    )
    .await;
    assert_eq!(v["error"]["detail"]["reason"], "held", "{v}");

    // The owner lifts them: herd files the same head again.
    let v = owner_submit(
        &mut r,
        "c_a54_clear_00001",
        "lit.clear",
        json!({"item": "demo/9"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let second = card_for(&r, "demo/9", A).await;
    assert_ne!(second.id, first.id);

    // The owner's own lit.force says hands off too, until the owner lifts it.
    let v = owner_submit(
        &mut r,
        "c_a54_force_00001",
        "lit.force",
        json!({"item": "demo/9", "reason": "I read it first"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    withdrawn_held(&r, &second.id).await;
    let v = owner_submit(
        &mut r,
        "c_a54_merge_00002",
        "pr.merge",
        json!({"item": "demo/9"}),
    )
    .await;
    assert_eq!(v["error"]["detail"]["reason"], "held", "{v}");
    let m = v["error"]["message"].as_str().unwrap();
    assert!(
        m.contains("held by a lit.force (I read it first)")
            && m.ends_with("herd item lit demo/9 --clear --hold force:owner"),
        "{v}"
    );
    assert!(hub.writes().is_empty(), "{:?}", hub.writes());
    let v = owner_submit(
        &mut r,
        "c_a54_clear_00002",
        "lit.clear",
        json!({"item": "demo/9"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let third = card_for(&r, "demo/9", A).await;

    // The item budget is spent: herd files nothing more of its own, but a merge spends
    // nothing, so the owner's click merges it.
    hold(
        &r,
        "demo/9",
        HoldSource::Budget,
        "the item spent $5.00 of $5.00",
    )
    .await;
    r.approve(&third.id).await;
    let c = r
        .wait_status(&third.id, &["refused", "failed", "done", "unknown"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let writes = hub.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0]["variables"]["sha"], A, "{writes:?}");
    r.until("the item is done", T, || async {
        item_state(&r, "demo/9").await == ItemState::Done
    })
    .await;
    r.shutdown().await;
}

/// The texts herd typed into the pane of `name`, oldest first.
fn prompts_to(r: &Rig, name: &str) -> Vec<String> {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name)
        .map(|q| q.params["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// The hand back's `result.again`, once herd has looked again.
async fn again(r: &Rig, id: &str) -> Vec<Value> {
    r.until("herd looks again", T, || async {
        r.command(id)
            .await
            .result
            .is_some_and(|v| v.to_value()["again"].is_array())
    })
    .await;
    r.command(id).await.result.unwrap().to_value()["again"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a54_a_hard_stop_hold_stops_an_auto_merge_after_the_file_is_gone() {
    // An earlier head changed a workflow file, and herd held the item for it. The pull
    // request's head now changes only src/widget.rs, so no hard stop is in play there, and
    // pr.merge is at auto: the hold still stops every merge until the owner clears it.
    let hub = hub(vec![CheckRun::passed("build")]);
    let mut r = forge_rig(&hub, true).await;
    item_9(&r).await;
    hold(
        &r,
        "demo/9",
        HoldSource::HardStop,
        "example-org/app#12 changes .github/workflows/ci.yml at bbb2222, a hard stop (.github/**)",
    )
    .await;
    let ok = milestone(&mut r, "c_a54_ready_00009", "demo/9", "ready").await;
    assert_eq!(ok["result"]["command"]["result"]["gate"]["head"], A, "{ok}");

    // Several forge polls pass: herd files no merge of its own, and the owner's is refused.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        merges(&r, "demo/9")
            .await
            .iter()
            .all(|c| c.status.as_str() != "done" && c.status.as_str() != "running"),
        "{:?}",
        merges(&r, "demo/9").await
    );
    let out = r.herd(None, None, &["--json", "merge", "demo/9"]).await;
    let e = json_of(&out);
    assert_eq!(e["error"]["detail"]["reason"], "held", "{out:?}");
    assert_eq!(
        e["error"]["message"],
        "item demo/9 is held by a hard stop (example-org/app#12 changes \
         .github/workflows/ci.yml at bbb2222, a hard stop (.github/**)), so herd merges it for \
         nobody until you lift that hold: clear it on the item's panel, or run herd item lit \
         demo/9 --clear --hold hard_stop",
        "{e}"
    );
    assert!(hub.writes().is_empty(), "{:?}", hub.writes());

    // The owner clears it: herd files the head again and, at auto, merges it.
    let v = owner_submit(
        &mut r,
        "c_a54_clear_00009",
        "lit.clear",
        json!({"item": "demo/9"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    r.until("the item is done", T, || async {
        item_state(&r, "demo/9").await == ItemState::Done
    })
    .await;
    let writes = hub.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0]["variables"]["sha"], A, "{writes:?}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a54_a_hand_back_withdraws_a_parked_nudge_whose_head_moved_and_a_held_item_merges_on_the_click(
) {
    let hub = hub(vec![CheckRun::passed("build")]);
    let mut r = forge_rig(&hub, true).await;
    r.wait_connected().await;

    // The worker of the pr item demo/3b, resting.
    let (planner, ppane) = r.planner().await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item",
                "add",
                "demo",
                "3b",
                "--title",
                "Add the widget",
                "--kind",
                "pr",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["item", "set", "demo/3b", "repo=example-org/app"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "spawn", "demo/3b"],
        )
        .await;
    assert_eq!(out.code, 8, "spawn: {out:?}");
    let spawn = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&spawn).await;
    let c = r
        .wait_status(&spawn, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "worker start: {c:?}");
    let worker = c.session_id.unwrap();
    let name = r.session(&worker).await.name.unwrap();
    r.until("the worker rests", T, || async {
        r.session(&worker).await.status.is_resting()
    })
    .await;

    // The owner takes the worker over; then its pull request turns up, and its checks fail
    // on A: the nudge herd files for them is parked.
    let v = owner_submit(
        &mut r,
        "c_a54_takeover_00001",
        "session.take_over",
        json!({"session": worker, "reason": "fixing the build by hand"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let typed = prompts_to(&r, &name).len();
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["item", "set", "demo/3b", "pr=12"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    hub.report(REPO, 12, vec![CheckRun::failed("build")]);
    r.until("the nudge for the checks is parked", T, || async {
        of_item(&r, "demo/3b", herd_protocol::CommandKind::NudgeCi)
            .await
            .iter()
            .any(|c| c.status.as_str() == "refused" && c.reason.as_deref() == Some("held"))
    })
    .await;
    let parked = of_item(&r, "demo/3b", herd_protocol::CommandKind::NudgeCi)
        .await
        .remove(0);

    // The owner pushes B, and its checks pass: the failure on A is over.
    hub.edit(REPO, 12, |p| {
        p.push(B);
        p.report(vec![CheckRun::passed("build")]);
    });
    r.until("herd reads B", T, || async {
        r.d()
            .store()
            .read(|v| v.fact(FactSource::Forge, "pr:example-org/app#12"))
            .await
            .unwrap()
            .is_some_and(|f| f.head == B)
    })
    .await;

    // The hand back: herd looks again at the nudge and withdraws it, since the head moved,
    // and types nothing.
    let v = owner_submit(
        &mut r,
        "c_a54_handback_00001",
        "session.hand_back",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let looked = again(&r, "c_a54_handback_00001").await;
    assert_eq!(looked.len(), 1, "{looked:?}");
    assert_eq!(looked[0]["parked"], parked.id.as_str(), "{looked:?}");
    assert_eq!(looked[0]["kind"], "nudge.ci", "{looked:?}");
    assert_eq!(looked[0]["withdrawn"], "head_moved", "{looked:?}");
    assert_eq!(
        looked[0]["why"],
        "the pull request's head moved from aaa1111 to bbb2222 since pr.ci_failed opened",
        "{looked:?}"
    );
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(prompts_to(&r, &name).len(), typed, "nothing is typed");
    assert!(of_item(&r, "demo/3b", herd_protocol::CommandKind::NudgeCi)
        .await
        .iter()
        .all(|c| c.status.as_str() != "done"));

    // The owner takes it over again, and the worker's report makes the item ready on B:
    // `pr.merge` is at auto, but while the owner holds a session of the item herd's own merge
    // waits for the click, and says why.
    let v = owner_submit(
        &mut r,
        "c_a54_takeover_00002",
        "session.take_over",
        json!({"session": worker, "reason": "reading the diff"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    r.d()
        .store()
        .write(Origin::herdd(), |tx| {
            tx.file_report("demo/3b", "done").map(drop)
        })
        .await
        .unwrap();
    let ok = milestone(&mut r, "c_a54_ready_00002", "demo/3b", "ready").await;
    assert_eq!(ok["result"]["command"]["result"]["gate"]["head"], B, "{ok}");
    let card = card_for(&r, "demo/3b", B).await;
    assert_eq!(card.level.as_deref(), Some("click"), "{card:?}");
    let trace = card.trace.clone().unwrap().to_value().to_string();
    assert!(
        trace.contains("\"taken_over\":\"demo-3b is taken over (reading the diff)\""),
        "{trace}"
    );
    assert!(hub.writes().is_empty(), "{:?}", hub.writes());

    // The owner's click merges it on B, hold or not.
    r.approve(&card.id).await;
    let c = r
        .wait_status(&card.id, &["refused", "failed", "done", "unknown"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let writes = hub.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0]["variables"]["sha"], B, "{writes:?}");
    r.shutdown().await;
}

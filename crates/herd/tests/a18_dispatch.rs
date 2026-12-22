//! `dispatch.next` in the whole story (wire.md section 8, data.md section 4): when an item's
//! dependencies are done, herdd files `dispatch.next` for it at that kind's level, and running
//! it starts the item's worker on the path `herd spawn` takes.
//!
//! The plan `demo` has a `pr` item `a` (its PR is read from a fake GitHub, so a test can merge
//! it) and items that depend on it. The level comes from the example `policy.toml` (`suggest`),
//! from an away window opened for new work (a grant), or from the profile a test writes.
//!
//! herdd files none of this until the approved `policy.toml` has a `[dispatch]` table, which
//! the example leaves commented out, and starts an item by itself only when that table sets
//! `max_workers`. Every rig here adds the table with a limit ([`dispatch_on`]) except
//! [`rig_plain`], the profile of an owner who never asked for dispatch.
//!
//! herdd also files none while herdr is not connected: the fake herdr is stopped and started
//! again to show that an outage costs an item nothing.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_forge::{ForgeError, GitHub};
use herd_protocol::{Ctx, Request, Response};
use herd_store::model::{Command, CommandFilter, Session};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);

/// GitHub as the fake answers it: one standing answer the test changes.
#[derive(Default)]
struct FakeHub {
    standing: Mutex<Option<Value>>,
}

impl GitHub for FakeHub {
    fn graphql(&self, _host: &str, _account: &str, _body: &Value) -> Result<Value, ForgeError> {
        Ok(self
            .standing
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| json!({"data": {"search": {"nodes": []}}})))
    }
}

impl FakeHub {
    /// `example-org/app#12`, open or merged.
    fn pr_12(&self, merged: bool) {
        let head = "aaa1111";
        let mut v = json!({
            "number": 12, "title": "Add the widget", "state": "OPEN", "isDraft": false,
            "createdAt": "2026-11-27T09:00:00Z", "updatedAt": "2026-11-27T09:30:00Z",
            "headRefName": "example-user/acme-123-widget", "headRefOid": head, "baseRefName": "main",
            "additions": 10, "deletions": 2, "author": {"login": "example-user"},
            "repository": {"nameWithOwner": "example-org/app", "visibility": "PRIVATE"},
            "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "reviewDecision": null, "mergeCommit": null,
            "commits": {"nodes": [{"commit": {"oid": head, "statusCheckRollup": {"state": "SUCCESS", "contexts": {"nodes": []}}}}]},
            "reviewThreads": {"nodes": []}
        });
        if merged {
            v["state"] = json!("MERGED");
            v["mergeCommit"] = json!({"oid": "mmm9999"});
        }
        *self.standing.lock().unwrap() =
            Some(json!({"data": {"search": {"nodes": []}, "p0": {"pullRequest": v}}}));
    }
}

/// `[dispatch]` in `policy.toml` with `max_workers = 8`, more workers than a test here
/// starts: herdd files `dispatch.next`, and may start an item by itself when the level says so.
fn dispatch_on(b: herd_testkit::ProfileBuilder) -> herd_testkit::ProfileBuilder {
    b.set("policy.toml", "dispatch.max_workers", 8i64.into())
}

/// A started rig with the forge on, the plan `demo`, its `pr` item `a` on `example-org/app#12`
/// (open), and one `task` item per name in `after_a` that depends on `a`. Its policy has the
/// `[dispatch]` table.
async fn rig(
    hub: &Arc<FakeHub>,
    after_a: &[&str],
    edit: impl FnOnce(herd_testkit::ProfileBuilder) -> herd_testkit::ProfileBuilder,
) -> Rig {
    rig_with(hub, after_a, false, edit).await
}

/// As [`rig`]; with `deny_a`, `[deny]` in `policy.toml` names the repository of `a`, so herd
/// starts nothing for `a` itself.
async fn rig_with(
    hub: &Arc<FakeHub>,
    after_a: &[&str],
    deny_a: bool,
    edit: impl FnOnce(herd_testkit::ProfileBuilder) -> herd_testkit::ProfileBuilder,
) -> Rig {
    rig_plain(hub, after_a, deny_a, |b| edit(dispatch_on(b))).await
}

/// As [`rig_with`], with the example `policy.toml` as it ships: no `[dispatch]` table.
async fn rig_plain(
    hub: &Arc<FakeHub>,
    after_a: &[&str],
    deny_a: bool,
    edit: impl FnOnce(herd_testkit::ProfileBuilder) -> herd_testkit::ProfileBuilder,
) -> Rig {
    hub.pr_12(false);
    let r = rig_forge(hub, deny_a, edit).await;
    for args in [
        vec![
            "item",
            "add",
            "demo",
            "a",
            "--kind",
            "pr",
            "--repo",
            "example-org/app",
        ],
        vec!["item", "set", "demo/a", "pr=12"],
    ] {
        let out = r.herd(None, None, &args).await;
        assert_eq!(out.code, 0, "{args:?}: {out:?}");
    }
    // herd reads the pull request while it is open. Only a merge herd saw happen leads to a
    // start herd makes itself, so a test that merges `a` must not race the first read.
    r.until("herd has read the open pull request", T, || async {
        r.d()
            .store()
            .read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12"))
            .await
            .is_ok_and(|f| f.is_some_and(|f| f.snapshot.to_value()["state"] == "open"))
    })
    .await;
    for key in after_a {
        let out = r
            .herd(
                None,
                None,
                &[
                    "item",
                    "add",
                    "demo",
                    key,
                    "--kind",
                    "task",
                    "--depends-on",
                    "a",
                ],
            )
            .await;
        assert_eq!(out.code, 0, "item add {key}: {out:?}");
    }
    r
}

/// A started rig with the forge on (it answers what `hub` holds) and the plan `demo`, with no
/// item yet. With `deny_app`, `[deny]` in `policy.toml` names `example-org/app`.
async fn rig_forge(
    hub: &Arc<FakeHub>,
    deny_app: bool,
    edit: impl FnOnce(herd_testkit::ProfileBuilder) -> herd_testkit::ProfileBuilder,
) -> Rig {
    rig_forge_with(hub, deny_app, None, edit).await
}

/// As [`rig_forge`]; `worktrees` is the `wt` stand-in herdd's executor gets.
async fn rig_forge_with(
    hub: &Arc<FakeHub>,
    deny_app: bool,
    worktrees: Option<Arc<dyn herd_exec::Worktrees>>,
    edit: impl FnOnce(herd_testkit::ProfileBuilder) -> herd_testkit::ProfileBuilder,
) -> Rig {
    let fake = herdr_client::fake::FakeHerdr::start()
        .await
        .expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        edit(b.set("policy.toml", "levels.\"session.start\"", "click".into()))
    })
    .await;
    if deny_app {
        let pfile = r.home.home.profile_dir().join("policy.toml");
        let text = std::fs::read_to_string(&pfile).unwrap();
        let denied = text.replace(
            "\"example-org/infra\"",
            "\"example-org/infra\", \"example-org/app\"",
        );
        assert_ne!(denied, text, "{text}");
        std::fs::write(&pfile, denied).unwrap();
    }
    r.forge = herdd::ForgeSetup {
        client: Some(hub.clone() as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.worktrees = worktrees;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let out = r
        .herd(
            None,
            None,
            &["register", "demo", "--create", "--title", "Demo plan"],
        )
        .await;
    assert_eq!(out.code, 0, "register: {out:?}");
    r
}

/// The `dispatch.next` commands of one item, oldest first.
async fn dispatches(r: &Rig, item: &str) -> Vec<Command> {
    let item = item.to_string();
    r.d()
        .store()
        .read(move |v| {
            v.commands(&CommandFilter {
                item: Some(item),
                kind: Some(herd_protocol::CommandKind::DispatchNext),
                ..CommandFilter::default()
            })
        })
        .await
        .unwrap()
}

async fn item_state(r: &Rig, item: &str) -> String {
    let item = item.to_string();
    r.d()
        .store()
        .read(move |v| v.item(&item))
        .await
        .unwrap()
        .unwrap()
        .state
        .as_str()
        .to_string()
}

/// `items.extra` of an item; null while there is no such item.
async fn item_extra(r: &Rig, item: &'static str) -> Value {
    r.d()
        .store()
        .read(move |v| v.item(item))
        .await
        .unwrap()
        .map(|i| i.extra.to_value())
        .unwrap_or(Value::Null)
}

/// A few rule ticks and forge polls.
async fn ticks(r: &Rig) {
    tokio::time::sleep(r.timings.rules_tick * 5).await;
}

/// The item's PR merges, and herd has seen it.
async fn merge_a(r: &Rig, hub: &FakeHub) {
    hub.pr_12(true);
    r.until("a is done", T, || async {
        item_state(r, "demo/a").await == "done"
    })
    .await;
}

/// The owner's own request on the board.
async fn owner_submit(r: &mut Rig, id: &str, kind: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": kind, "params": params}),
    )
    .await
}

/// `cmd.submit` on herdd's socket from a pane's environment, or as `local` with no `ctx`.
async fn socket_submit(r: &Rig, ctx: Option<Ctx>, id: &str, kind: &str, params: Value) -> Value {
    let socket = r.home.home.socket();
    let req = json!({"id": id, "kind": kind, "params": params});
    tokio::task::spawn_blocking(move || {
        let mut req = Request::new("a18", "cmd.submit", req.as_object().unwrap().clone());
        req.ctx = ctx;
        match herd::client::call(&socket, &req, Duration::from_secs(10)).unwrap() {
            Response::Ok { result, .. } => json!({ "result": result }),
            Response::Err { error, .. } => json!({ "error": error }),
        }
    })
    .await
    .unwrap()
}

/// How many times herdd installed a tightening of a profile file by itself.
async fn tightenings(r: &Rig) -> usize {
    r.events()
        .await
        .iter()
        .filter(|e| {
            e.kind == "policy.tightened" && e.payload.to_value()["detail"]["class"] == "tighten"
        })
        .count()
}

/// `herd away ARGS` from a shell, approved on the board: the window is open.
async fn away(r: &mut Rig, args: &[&str]) {
    let out = r.herd(None, None, args).await;
    assert_eq!(out.code, 8, "herd away waits for the owner: {out:?}");
    let pending = r
        .rpc(
            "cmd.list",
            json!({"statuses": ["suggested"], "kinds": ["grant.create"]}),
        )
        .await;
    let id = pending["result"]["commands"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no grant.create waits: {pending}"))
        .to_string();
    let yes = r
        .rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await;
    assert!(yes.get("result").is_some(), "{yes}");
}

/// The live worker of an item, if it has one.
async fn worker_of(r: &Rig, item: &str) -> Option<Session> {
    r.live_sessions()
        .await
        .into_iter()
        .find(|s| s.item_id.as_deref() == Some(item) && s.role.as_deref() == Some("worker"))
}

/// Waits for the item's worker to be live and its item `running`.
async fn started(r: &Rig, item: &str) -> Session {
    r.until(&format!("a live worker of {item}"), T, || async {
        worker_of(r, item).await.is_some() && item_state(r, item).await == "running"
    })
    .await;
    worker_of(r, item).await.unwrap()
}

/// The owner closes a session at once, and it has ended.
async fn close(r: &mut Rig, id: &str, session: &str) {
    let v = owner_submit(
        r,
        id,
        "session.close",
        json!({"session": session, "force": true}),
    )
    .await;
    assert!(v.get("result").is_some(), "close {session}: {v}");
    let sid = session.to_string();
    r.until("the session ended", T, || async {
        r.session(&sid).await.state.as_str() != "live"
    })
    .await;
}

/// A started rig without a forge whose policy has the `[dispatch]` table.
async fn ready_with_dispatch() -> Rig {
    let fake = herdr_client::fake::FakeHerdr::start()
        .await
        .expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        dispatch_on(b.set("policy.toml", "levels.\"session.start\"", "click".into()))
    })
    .await;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

/// The notices herd raised about an item, oldest first.
async fn notices_about(r: &Rig, item: &str) -> Vec<String> {
    r.events()
        .await
        .iter()
        .filter(|e| e.kind == "notice.raised" && e.item_id.as_deref() == Some(item))
        .filter_map(|e| e.payload.to_value()["text"].as_str().map(str::to_string))
        .collect()
}

/// Waits until a change to the profile waits for the owner's approval.
async fn approval_waits(r: &mut Rig) -> Value {
    let deadline = std::time::Instant::now() + T;
    loop {
        let show = r.rpc("policy.show", json!({})).await;
        if show["result"]["pending"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
        {
            return show;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no approval waits: {show}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The mistake this catches: filing by default. A build with dispatch in it, installed over a
/// profile that never asked for it, filed a card for every ready item within a second. With
/// the example policy as it ships herd files none, at any level and inside a window for new
/// work. Adding `[dispatch]` loosens: it waits for the owner's approval, and then herd files.
/// Taking it out holds at once, and the cards that wait are withdrawn. The owner's own
/// request never needed the table.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn herd_dispatches_only_while_the_approved_policy_has_the_dispatch_table() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig_plain(&hub, &["b", "c"], false, |b| b).await;
    // `a` waits for nothing and is ready from the start; `b` and `c` once it merges.
    ticks(&r).await;
    merge_a(&r, &hub).await;
    ticks(&r).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    // The window raises the kind, and the level in force is still `click`: without a
    // `[dispatch]` table that sets `max_workers` herd starts nothing by itself.
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(shown["result"]["levels"]["dispatch.next"], "click");
    ticks(&r).await;
    ticks(&r).await;
    for item in ["demo/a", "demo/b", "demo/c"] {
        let all = dispatches(&r, item).await;
        assert!(all.is_empty(), "{item}: {all:?}");
    }
    assert!(r.requests("agent.start").is_empty());
    let end = r.herd(None, None, &["away", "--end"]).await;
    assert_eq!(end.code, 0, "{end:?}");
    // The owner's own request on the board starts `c` without the table.
    let own = owner_submit(
        &mut r,
        "c_a18ownnotable00001",
        "dispatch.next",
        json!({"item": "demo/c"}),
    )
    .await;
    assert!(own.get("result").is_some(), "{own}");
    started(&r, "demo/c").await;
    assert_eq!(r.requests("agent.start").len(), 1);
    // The table is written. Until the owner approves it, nothing changes.
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let plain = std::fs::read_to_string(&pfile).unwrap();
    assert!(!plain.contains("[dispatch]"), "{plain}");
    std::fs::write(&pfile, format!("{plain}\n[dispatch]\nmax_workers = 2\n")).unwrap();
    let show = approval_waits(&mut r).await;
    let ack = show["result"]["pending"][0]["command"].as_str().unwrap();
    let diff = r.rpc("ack.diff", json!({"id": ack})).await;
    assert!(
        diff.to_string().contains(
            "adds [dispatch]: herd files dispatch.next for each item that becomes ready, at \
             that kind's level, and may start items by itself, at most 2 workers at once"
        ),
        "the approval says what it switches on: {diff}"
    );
    ticks(&r).await;
    assert!(dispatches(&r, "demo/b").await.is_empty());
    r.ack_all().await;
    r.until("the card of b", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    let card = dispatches(&r, "demo/b").await.remove(0);
    assert_eq!(
        (
            card.status.as_str(),
            card.level.as_deref(),
            card.actor_kind.as_str()
        ),
        ("suggested", Some("suggest"), "herdd"),
        "{card:?}"
    );
    // The table goes: that tightens, so it holds at once, with no approval. The card is
    // withdrawn and no other comes.
    let before = tightenings(&r).await;
    std::fs::write(&pfile, &plain).unwrap();
    r.until("the table's removal is installed", T, || async {
        tightenings(&r).await > before
    })
    .await;
    r.until("the card of b is withdrawn", T, || async {
        let c = r.command(&card.id).await;
        c.status.as_str() == "dismissed" && c.reason.as_deref() == Some("dispatch_off")
    })
    .await;
    ticks(&r).await;
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert_eq!(item_state(&r, "demo/b").await, "todo");
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// The mistake this catches: inside a window for new work, anyone who could make an item
/// made herd start a worker. An item that waits for nothing is ready the moment it exists,
/// so a shell's `herd item add`, a note written in the plan folder and a note edit that takes
/// `depends_on` away each started one, though the same caller's `herd spawn` waits for the
/// owner's click. herd starts by itself only what a merge it watched led to; each of these
/// is a card with an approve button.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_item_nobody_waited_for_gets_a_card_and_not_a_worker_even_at_auto() {
    let mut r = ready_with_dispatch().await;
    let out = r
        .herd(
            None,
            None,
            &["register", "demo", "--create", "--title", "Demo plan"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(shown["result"]["levels"]["dispatch.next"], "auto");
    // A shell makes an item, and says how its worker should run.
    let out = r
        .herd(
            None,
            None,
            &[
                "item", "add", "demo", "zz", "--kind", "task", "--perm", "ask",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    // A process writes a note in the plan folder, and another whose dependency it then
    // takes away.
    let plan = r
        .scratch
        .path()
        .join("notes/plans")
        .canonicalize()
        .unwrap()
        .join("Widget Rollout");
    let write = |name: &str, front: &str| {
        std::fs::create_dir_all(&plan).unwrap();
        std::fs::write(plan.join(name), format!("---\n{front}\n---\n")).unwrap();
    };
    write("Widget Rollout.md", "title: Widget Rollout\nslug: wr");
    write(
        "PR 1 - Free.md",
        "title: PR 1 - Free\nid: 1\nrepo: widgets\ndepends_on: none",
    );
    write(
        "PR 2 - Next.md",
        "title: PR 2 - Next\nid: 2\nrepo: widgets\ndepends_on: [1]",
    );
    r.until("wr/2 waits for wr/1", T, || async {
        r.d()
            .store()
            .read(|v| v.deps("wr/2"))
            .await
            .is_ok_and(|d| d.len() == 1)
    })
    .await;
    write(
        "PR 2 - Next.md",
        "title: PR 2 - Next\nid: 2\nrepo: widgets\ndepends_on: none",
    );
    for item in ["demo/zz", "wr/1", "wr/2"] {
        r.until(&format!("a card for {item}"), T, || async {
            !dispatches(&r, item).await.is_empty()
        })
        .await;
    }
    ticks(&r).await;
    for item in ["demo/zz", "wr/1", "wr/2"] {
        let all = dispatches(&r, item).await;
        assert_eq!(all.len(), 1, "{item}: {all:?}");
        assert_eq!(
            (
                all[0].status.as_str(),
                all[0].level.as_deref(),
                all[0].actor_kind.as_str()
            ),
            ("suggested", Some("click"), "herdd"),
            "{item}: {:?}",
            all[0]
        );
        assert_eq!(item_state(&r, item).await, "todo");
    }
    assert!(r.requests("agent.start").is_empty());
    // The card shows what the item's maker asked for, and the owner's approve starts it.
    let zz = dispatches(&r, "demo/zz").await.remove(0);
    assert_eq!(zz.params.to_value()["perm"], "ask", "{zz:?}");
    r.approve(&zz.id).await;
    let worker = started(&r, "demo/zz").await;
    assert_eq!(worker.perm.as_deref(), Some("ask"), "{worker:?}");
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// The card herd filed for an item: one command, waiting for the owner's click, and no worker.
async fn assert_click_card(r: &Rig, item: &str) -> Command {
    let all = dispatches(r, item).await;
    assert_eq!(all.len(), 1, "{item}: {all:?}");
    assert_eq!(
        (
            all[0].status.as_str(),
            all[0].level.as_deref(),
            all[0].actor_kind.as_str()
        ),
        ("suggested", Some("click"), "herdd"),
        "{item}: {:?}",
        all[0]
    );
    assert_eq!(item_state(r, item).await, "todo", "{item}");
    all[0].clone()
}

/// The mistake this catches: taking the time a dependency was done from what a caller wrote.
/// A dependency that arrives `done` carries the time its note or its import gives, and a time
/// in the future is later than anything herd does to the item that waits for it. So a note
/// with a merged `prs:` entry dated 2099, or a shell's `plan.import` of a `done` item dated
/// 2099, made the next item look as if a merge had just led to it, and herd started its
/// worker inside a window for new work with no click. herd reads how a dependency became done
/// from its own log: one that arrived `done` leads to nothing herd starts itself, and its
/// date does not bring a dismissed card back either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dependency_that_arrives_done_leads_to_no_start_herd_makes_itself() {
    let mut r = ready_with_dispatch().await;
    let out = r
        .herd(
            None,
            None,
            &["register", "demo", "--create", "--title", "Demo plan"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    // Notes in the plan folder: a merged pull request dated in the future, and the item that
    // depends on it.
    let plan = r
        .scratch
        .path()
        .join("notes/plans")
        .canonicalize()
        .unwrap()
        .join("Widget Rollout");
    std::fs::create_dir_all(&plan).unwrap();
    let write = |name: &str, front: &str| {
        std::fs::write(plan.join(name), format!("---\n{front}\n---\n")).unwrap();
    };
    write("Widget Rollout.md", "title: Widget Rollout\nslug: wr");
    write(
        "PR 1 - Core.md",
        "title: PR 1 - Core\nprs:\n  - id: 1\n    repo: widgets\n    status: merged\n    \
         updated: \"2099-01-02T10:00Z\"",
    );
    write(
        "PR 2 - Next.md",
        "title: PR 2 - Next\nid: 2\nkind: task\ndepends_on: [1]",
    );
    // A shell imports a plan whose one item is done in the future, and adds an item that
    // depends on it.
    let v = socket_submit(
        &r,
        None,
        "c_a18forgedimport0000000001",
        "plan.import",
        json!({
            "plan": {"id": "fz", "title": "Forged", "source_kind": "none"},
            "items": [{"key": "a", "state": "done", "updated_at": "2099-01-01T00:00:00Z"}],
        }),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let out = r
        .herd(
            None,
            None,
            &[
                "item",
                "add",
                "fz",
                "b",
                "--kind",
                "task",
                "--depends-on",
                "a",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    for item in ["wr/2", "fz/b"] {
        r.until(&format!("a card for {item}"), T, || async {
            !dispatches(&r, item).await.is_empty()
        })
        .await;
    }
    ticks(&r).await;
    assert_eq!(item_state(&r, "wr/1").await, "done");
    assert_eq!(item_state(&r, "fz/a").await, "done");
    for item in ["wr/2", "fz/b"] {
        let card = assert_click_card(&r, item).await;
        // A dismissed card stays dismissed: the readiness did not begin in 2099.
        let gone = r.rpc("cmd.dismiss", json!({"id": card.id})).await;
        assert_eq!(gone["result"]["command"]["status"], "dismissed", "{gone}");
    }
    ticks(&r).await;
    for item in ["wr/2", "fz/b"] {
        assert_eq!(dispatches(&r, item).await.len(), 1, "{item}");
        assert_eq!(item_state(&r, item).await, "todo", "{item}");
    }
    assert!(r.requests("agent.start").is_empty());
    r.shutdown().await;
}

/// The mistake this catches: counting any merged pull request as a merge that led to the
/// next item. A caller who may write items made a `pr` item, made a second one that depends
/// on it, and then recorded a pull request on the first that had merged long before. herd
/// marked the first item done on its next read of GitHub and started the worker of the
/// second, seconds after three shell commands and with no click. Only a merge herd saw
/// happen counts: the pull request was open when herd read it before, and merged now. One
/// herd finds already merged finishes its item and leads to a card.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pull_request_that_had_already_merged_leads_to_no_start_herd_makes_itself() {
    let hub = Arc::new(FakeHub::default());
    hub.pr_12(true);
    let mut r = rig_forge(&hub, false, dispatch_on).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    // `a` is recorded on a pull request herd has never read, `x` on one it then knows merged.
    for (first, next) in [("a", "b"), ("x", "y")] {
        let pr = format!("demo/{first}");
        for args in [
            vec![
                "item",
                "add",
                "demo",
                first,
                "--kind",
                "pr",
                "--repo",
                "example-org/app",
            ],
            vec![
                "item",
                "add",
                "demo",
                next,
                "--kind",
                "task",
                "--depends-on",
                first,
            ],
            vec!["item", "set", pr.as_str(), "pr=12"],
        ] {
            let out = r.herd(None, None, &args).await;
            assert_eq!(out.code, 0, "{args:?}: {out:?}");
        }
        r.until(&format!("{first} is done"), T, || async {
            item_state(&r, &pr).await == "done"
        })
        .await;
        let waits = format!("demo/{next}");
        r.until(&format!("a card for {next}"), T, || async {
            !dispatches(&r, &waits).await.is_empty()
        })
        .await;
        ticks(&r).await;
        assert_click_card(&r, &waits).await;
    }
    assert!(r.requests("agent.start").is_empty());
    // The log says how each became done.
    let whys: Vec<String> = r
        .events()
        .await
        .iter()
        .filter(|e| e.kind == "item.state")
        .map(|e| e.payload.to_value())
        .filter(|p| p["to"] == "done")
        .filter_map(|p| p["why"].as_str().map(str::to_string))
        .collect();
    assert_eq!(whys, ["pr already merged", "pr already merged"]);
    r.shutdown().await;
}

/// A database an older herd wrote, after the upgrade. That herd made an item `done` with
/// `why: "pr merged"` for every merged pull request, also for one that had merged before it
/// first read it. The mistake this catches: reading those events as merges herd watched.
/// The owner upgrades, sets `max_workers` and opens a window for new work, and herd started
/// what waited behind such an item with no click. An event from then leads to a card.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_an_older_herd_recorded_leads_to_a_card_after_the_upgrade() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    // The event as the older herd wrote it.
    r.d()
        .store()
        .write(herd_store::model::Origin::herdd(), |tx| {
            tx.transition_item(
                "demo/a",
                herd_protocol::ItemState::Done,
                "pr merged",
                herd_store::model::TransitionData {
                    base_sha: None,
                    done_ref: Some("0123abc".into()),
                },
            )
            .map(drop)
        })
        .await
        .unwrap();
    r.until("a card for b", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    ticks(&r).await;
    let card = assert_click_card(&r, "demo/b").await;
    assert_eq!(
        card.params.to_value()["why"],
        "a merged; b can start",
        "{card:?}"
    );
    assert!(r.requests("agent.start").is_empty());
    r.shutdown().await;
}

/// The mistake this catches: a refusal for something the item lacked was final and silent. A
/// `pr` item added a moment before its repository was set got one refused `dispatch.next`
/// (`repo`) and was never dispatched after that, with nothing on the board. herd says so in a
/// notice, and files again once the item has changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dispatch_refused_for_what_the_item_lacks_says_so_and_returns_when_it_is_set() {
    let mut r = ready_with_dispatch().await;
    for args in [
        vec!["register", "demo", "--create", "--title", "Demo plan"],
        vec!["item", "add", "demo", "p1", "--kind", "pr"],
    ] {
        let out = r.herd(None, None, &args).await;
        assert_eq!(out.code, 0, "{args:?}: {out:?}");
    }
    r.until("the first dispatch of p1", T, || async {
        !dispatches(&r, "demo/p1").await.is_empty()
    })
    .await;
    ticks(&r).await;
    let all = dispatches(&r, "demo/p1").await;
    assert_eq!(all.len(), 1, "once, not once a tick: {all:?}");
    assert_eq!(
        (all[0].status.as_str(), all[0].reason.as_deref()),
        ("refused", Some("repo")),
        "{:?}",
        all[0]
    );
    let notices = notices_about(&r, "demo/p1").await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(
        notices[0],
        format!(
            "herd did not start demo/p1: dispatch.next {} was refused (repo). herd files it \
             again when the item changes; to start it yourself, use herd spawn",
            all[0].id
        )
    );
    // The notice is on the board.
    let b = r.rpc("board.get", json!({})).await;
    assert!(
        b["result"]["sections"]["notices"]
            .to_string()
            .contains("herd did not start demo/p1"),
        "{b}"
    );
    let out = r
        .herd(
            None,
            None,
            &["item", "set", "demo/p1", "repo=example-org/app"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    r.until("the card of p1", T, || async {
        dispatches(&r, "demo/p1").await.len() == 2
    })
    .await;
    let card = dispatches(&r, "demo/p1").await.remove(1);
    assert_eq!(
        (card.status.as_str(), card.level.as_deref()),
        ("suggested", Some("suggest")),
        "{card:?}"
    );
    ticks(&r).await;
    assert_eq!(dispatches(&r, "demo/p1").await.len(), 2);
    assert_eq!(notices_about(&r, "demo/p1").await.len(), 1);
    r.shutdown().await;
}

/// A start herd made itself has nobody waiting for its answer. The mistake this catches: when
/// it failed, nothing on the board said so, and herd files no second one. A notice names the
/// item and the reason. It is the one notice of that start: what the start has to say about
/// its session (here a session that is live with nothing typed) ends the same notice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_herd_made_itself_that_fails_raises_a_notice() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    // The agent comes up with a draft in its composer: herd types nothing, and the start
    // ends `failed`.
    r.fake.on_agent_start(herdr_client::fake::LaunchPlan {
        delay: Duration::ZERO,
        outcome: herdr_client::fake::LaunchOutcome::Ready {
            status: herdr_client::AgentStatus::Idle,
            screen: Some(sample("idle-unsent")),
            session: None,
        },
    });
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    merge_a(&r, &hub).await;
    r.until("the dispatch of b", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    let c = dispatches(&r, "demo/b").await.remove(0);
    let c = r
        .wait_status(&c.id, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(
        (
            c.status.as_str(),
            c.reason.as_deref(),
            c.actor_kind.as_str()
        ),
        ("failed", Some("composer_not_empty"), "herdd"),
        "{c:?}"
    );
    let session = c.session_id.clone().expect("the start made a session");
    // Every notice about the item or about its session: a second one about the session
    // alone would be the mistake.
    let notices: Vec<String> = r
        .events()
        .await
        .iter()
        .filter(|e| e.kind == "notice.raised")
        .filter(|e| {
            e.item_id.as_deref() == Some("demo/b")
                || e.session_id.as_deref() == Some(session.as_str())
        })
        .map(|e| e.payload.to_value()["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        notices,
        [format!(
            "the start herd made for demo/b failed: dispatch.next {} (composer_not_empty). \
             herd does not file it again while the item stays ready; look at its pane if one \
             opened, or start it yourself with herd spawn. session {session}: the first \
             prompt was not typed (composer: NotEmpty(UnsentText)); the session is live: \
             close it or type yourself",
            c.id
        )]
    );
    assert_eq!(notices_about(&r, "demo/b").await, notices);
    ticks(&r).await;
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// The "Why" of the item: when `a` merges, herd files `dispatch.next` for the item that
/// depended on it, at the level of the example policy (`suggest`): a card that says why, which
/// the owner can only dismiss or do by hand. Before this, nothing filed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_files_dispatch_next_for_the_dependent_at_its_level() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    // `b` waits for `a`: nothing is filed for it.
    ticks(&r).await;
    assert!(dispatches(&r, "demo/b").await.is_empty());
    merge_a(&r, &hub).await;
    r.until("dispatch.next for b", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    let c = dispatches(&r, "demo/b").await.remove(0);
    assert_eq!(
        (c.status.as_str(), c.level.as_deref(), c.actor_kind.as_str()),
        ("suggested", Some("suggest"), "herdd"),
        "{c:?}"
    );
    let p = c.params.to_value();
    assert_eq!(p["item"], "demo/b", "{p}");
    assert_eq!(p["why"], "a merged; b can start", "{p}");
    // What would start is shown before anyone says yes.
    assert_eq!(
        (&p["harness"], &p["perm"]),
        (&json!("claude"), &json!("reviewed"))
    );
    // It is a card on the board, and nothing reached herdr.
    let b = r.rpc("board.get", json!({})).await;
    let row = b["result"]["sections"]["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key"] == format!("command:{}", c.id))
        .unwrap_or_else(|| panic!("no card: {b}"));
    assert_eq!(
        (
            &row["why"],
            &row["item"]["id"],
            &row["commands"][0]["level"]
        ),
        (&json!("suggestion"), &json!("demo/b"), &json!("suggest")),
        "{row}"
    );
    assert!(r.requests("agent.start").is_empty());
    // At suggest there is no approve: the owner does it by hand, or dismisses it.
    let no = r.rpc("cmd.approve", json!({"id": c.id})).await;
    assert_eq!(no["error"]["detail"]["reason"], "level", "{no}");
    // One per time the item becomes ready: more ticks file nothing, and a dismissed card does
    // not come back.
    ticks(&r).await;
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    let gone = r.rpc("cmd.dismiss", json!({"id": c.id})).await;
    assert_eq!(gone["result"]["command"]["status"], "dismissed", "{gone}");
    ticks(&r).await;
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert_eq!(item_state(&r, "demo/b").await, "todo");
    r.shutdown().await;
}

/// Inside an away window opened for new work, herd starts the dependent itself: the same
/// start `herd spawn` asks for, with the worker role's harness and permission mode. A window
/// opened without `--new-work` leaves `dispatch.next` at `suggest`, and the deny list holds
/// for a dispatch as for any act: `a` itself, in a denied repository, is never started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inside_an_away_window_opened_for_new_work_herd_starts_the_dependent() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig_with(&hub, &["b"], true, |b| b).await;
    away(&mut r, &["away", "--for", "2h"]).await;
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(shown["result"]["levels"]["dispatch.next"], "suggest");
    let end = r.herd(None, None, &["away", "--end"]).await;
    assert_eq!(end.code, 0, "{end:?}");
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(
        shown["result"]["levels"]["dispatch.next"], "auto",
        "{shown}"
    );
    // Nothing starts while `a` is open: `b` waits for it, and `a` is in a denied repository
    // (refused once, not once a tick).
    ticks(&r).await;
    assert!(dispatches(&r, "demo/b").await.is_empty());
    let a = dispatches(&r, "demo/a").await;
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(
        (a[0].status.as_str(), a[0].reason.as_deref()),
        ("refused", Some("deny_list")),
        "{:?}",
        a[0]
    );
    assert!(r.requests("agent.start").is_empty());
    merge_a(&r, &hub).await;
    let worker = started(&r, "demo/b").await;
    let all = dispatches(&r, "demo/b").await;
    assert_eq!(all.len(), 1, "{all:?}");
    let c = r
        .wait_status(&all[0].id, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.level.as_deref(), c.actor_kind.as_str()),
        ("done", Some("auto"), "herdd"),
        "{c:?}"
    );
    // The command's session is the worker, started as the worker role is set up.
    assert_eq!(c.session_id.as_deref(), Some(worker.id.as_str()));
    assert_eq!(
        (worker.harness.as_str(), worker.perm.as_deref()),
        ("claude", Some("reviewed")),
        "{worker:?}"
    );
    assert_eq!(r.requests("agent.start").len(), 1);
    // Once, not once a tick.
    ticks(&r).await;
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// A lane for the plan's `task` items whose dark light raises `dispatch.next`.
const DARK_TASKS_LANE: &str = r#"
[[lane]]
name = "tasks"
match = { kind = "task" }
dark = { "dispatch.next" = "auto" }
max_hours = 8
"#;

/// The owner writes the lane `name` (the text `lane`) into `policy.toml`, approves it, and
/// switches it dark for two hours.
async fn switch_dark(r: &mut Rig, lane: &str, name: &str) {
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{lane}")).unwrap();
    approval_waits(r).await;
    r.ack_all().await;
    let deadline = std::time::Instant::now() + T;
    loop {
        let shown = r.rpc("policy.show", json!({})).await;
        if shown["result"]["lanes"][0]["name"] == name {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "herdd has not loaded the lane: {shown}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let until = herd_protocol::format_ms(r.clock.advance(0) + 2 * 3_600_000);
    let dark = owner_submit(
        r,
        &format!("c_a18dark{name}00000001"),
        "grant.create",
        json!({"origin": "lane", "lane": name, "light": "dark", "expires_at": until}),
    )
    .await;
    assert_eq!(dark["result"]["command"]["status"], "done", "{dark}");
}

/// Lanes and dispatch in one profile. The switch of a lane whose table names `dispatch.next`
/// raises it for that lane's items, as a window for new work does for every item: under a
/// dark lane herd starts the dependent when the merge it watched happens. An item that is
/// forced Lit is out of the switch's reach and gets a card at the file's level. The mistakes
/// this catches: a dispatch rule that decides without the item's lane (a card for both), and
/// one that does not see a hold (a worker for both).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn under_a_dark_lane_herd_starts_the_dependent_and_not_an_item_forced_lit() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b", "c"], |b| b).await;
    switch_dark(&mut r, DARK_TASKS_LANE, "tasks").await;
    // `c` needs the owner's eyes whatever the light.
    let held = owner_submit(
        &mut r,
        "c_a18forcec000000001",
        "lit.force",
        json!({"item": "demo/c", "reason": "a look first"}),
    )
    .await;
    assert_eq!(held["result"]["command"]["status"], "done", "{held}");
    for (item, level) in [("demo/b", "auto"), ("demo/c", "suggest")] {
        let shown = r
            .rpc(
                "policy.show",
                json!({"kind": "dispatch.next", "item": item}),
            )
            .await;
        assert_eq!(shown["result"]["level"], level, "{item}: {shown}");
    }
    // Nothing starts while `a` is open.
    ticks(&r).await;
    assert!(dispatches(&r, "demo/b").await.is_empty());
    assert!(r.requests("agent.start").is_empty());

    merge_a(&r, &hub).await;
    started(&r, "demo/b").await;
    let b = dispatches(&r, "demo/b").await;
    assert_eq!(b.len(), 1, "{b:?}");
    let ran = r
        .wait_status(&b[0].id, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(
        (ran.status.as_str(), ran.level.as_deref()),
        ("done", Some("auto")),
        "{ran:?}"
    );
    // The command's own trace says what raised it: the lane's switch, in step 3.
    let trace = ran.trace.as_ref().expect("a trace").to_value();
    let lane = trace
        .as_array()
        .and_then(|t| t.iter().find(|l| l["layer"] == "lane"))
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(
        (&lane["lane"], &lane["light"], &lane["level"]),
        (&json!("tasks"), &json!("dark"), &json!("auto")),
        "{trace}"
    );
    // The held item is ready too, and gets the card the file's level gives it.
    r.until("a card for c", T, || async {
        !dispatches(&r, "demo/c").await.is_empty()
    })
    .await;
    ticks(&r).await;
    let c = dispatches(&r, "demo/c").await;
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(
        (c[0].status.as_str(), c[0].level.as_deref()),
        ("suggested", Some("suggest")),
        "{:?}",
        c[0]
    );
    assert_eq!(item_state(&r, "demo/c").await, "todo");
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// A card that waits at `suggest` when a window for new work opens is taken back and filed
/// again, and then runs. A card the owner dismissed stays dismissed: the window does not
/// start what the owner said no to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_for_new_work_starts_what_waited_but_not_what_the_owner_dismissed() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b", "c"], |b| b).await;
    merge_a(&r, &hub).await;
    r.until("two cards", T, || async {
        dispatches(&r, "demo/b").await.len() == 1 && dispatches(&r, "demo/c").await.len() == 1
    })
    .await;
    let no = dispatches(&r, "demo/c").await.remove(0);
    let gone = r.rpc("cmd.dismiss", json!({"id": no.id})).await;
    assert_eq!(gone["result"]["command"]["status"], "dismissed", "{gone}");
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    started(&r, "demo/b").await;
    let b = dispatches(&r, "demo/b").await;
    assert_eq!(b.len(), 2, "{b:?}");
    assert_eq!(
        (b[0].status.as_str(), b[0].reason.as_deref()),
        ("dismissed", Some("superseded")),
        "{:?}",
        b[0]
    );
    let ran = r
        .wait_status(&b[1].id, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(
        (ran.status.as_str(), ran.level.as_deref()),
        ("done", Some("auto"))
    );
    ticks(&r).await;
    assert_eq!(dispatches(&r, "demo/c").await.len(), 1);
    assert_eq!(item_state(&r, "demo/c").await, "todo");
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// The mistake this catches: the owner's no lasting only until someone changed the item. The
/// owner dismissed the card of an item. A shell then made that item depend on an item whose
/// pull request was still open, and when herd saw it merge inside a window for new work, the
/// dismissed item was ready a second time with a watched merge behind it, and herd started
/// it with no click. It gets the card of its new readiness, with an approve button, and
/// nothing starts; the item nobody said no to starts as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_owner_dismissed_is_a_card_again_when_a_new_dependency_merges() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    let out = r
        .herd(None, None, &["item", "add", "demo", "c", "--kind", "task"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    r.until("a card for c", T, || async {
        dispatches(&r, "demo/c").await.len() == 1
    })
    .await;
    let no = dispatches(&r, "demo/c").await.remove(0);
    let gone = r.rpc("cmd.dismiss", json!({"id": no.id})).await;
    assert_eq!(gone["result"]["command"]["status"], "dismissed", "{gone}");
    let out = r
        .herd(None, None, &["item", "set", "demo/c", "--depends-on", "a"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    merge_a(&r, &hub).await;
    started(&r, "demo/b").await;
    r.until("the command of the new readiness of c", T, || async {
        dispatches(&r, "demo/c").await.len() == 2
    })
    .await;
    ticks(&r).await;
    let c = dispatches(&r, "demo/c").await;
    assert_eq!(c.len(), 2, "{c:?}");
    assert_eq!(
        (c[1].status.as_str(), c[1].level.as_deref()),
        ("suggested", Some("click")),
        "{:?}",
        c[1]
    );
    assert_eq!(item_state(&r, "demo/c").await, "todo");
    assert_eq!(r.requests("agent.start").len(), 1);
    // The click is still the owner's to give.
    r.approve(&c[1].id).await;
    started(&r, "demo/c").await;
    r.shutdown().await;
}

/// At `click` the card is an approval, and approving it starts the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn at_click_the_owner_approves_the_card_and_the_worker_starts() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| {
        b.set("policy.toml", "levels.\"dispatch.next\"", "click".into())
    })
    .await;
    merge_a(&r, &hub).await;
    r.until("the card", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    let c = dispatches(&r, "demo/b").await.remove(0);
    assert_eq!(
        (c.status.as_str(), c.level.as_deref()),
        ("suggested", Some("click")),
        "{c:?}"
    );
    assert!(r.requests("agent.start").is_empty());
    r.approve(&c.id).await;
    let worker = started(&r, "demo/b").await;
    let c = r
        .wait_status(&c.id, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.session_id.as_deref(), Some(worker.id.as_str()));
    ticks(&r).await;
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    r.shutdown().await;
}

/// A start that waits, and a worker that runs, mean no `dispatch.next`: the planner may still
/// spawn workers itself, and whoever asked first, the act check refuses the second start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiting_start_or_a_live_worker_means_no_second_start() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b", "c"], |b| b).await;
    let (planner, pane) = r.planner().await;
    let starts = r.requests("agent.start").len();
    // The planner asks for `b` itself: its start waits for the owner's click.
    let out = r
        .herd(Some(&pane), Some(&planner), &["--json", "spawn", "demo/b"])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let spawn_b = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    merge_a(&r, &hub).await;
    // `c` gets its card; `b` gets none while that start waits.
    r.until("the card of c", T, || async {
        !dispatches(&r, "demo/c").await.is_empty()
    })
    .await;
    ticks(&r).await;
    assert!(dispatches(&r, "demo/b").await.is_empty());
    let no = owner_submit(
        &mut r,
        "c_a18ownerb000000001",
        "dispatch.next",
        json!({"item": "demo/b"}),
    )
    .await;
    assert_eq!(no["error"]["code"], "precondition", "{no}");
    assert_eq!(no["error"]["detail"]["reason"], "start_waiting", "{no}");
    // The owner approves the planner's start: `b` has its worker, and still no dispatch.
    r.approve(&spawn_b).await;
    started(&r, "demo/b").await;
    ticks(&r).await;
    assert!(dispatches(&r, "demo/b").await.is_empty());
    let no = owner_submit(
        &mut r,
        "c_a18ownerb000000002",
        "dispatch.next",
        json!({"item": "demo/b"}),
    )
    .await;
    assert_eq!(no["error"]["code"], "precondition", "{no}");
    assert_eq!(no["error"]["detail"]["reason"], "state", "{no}");
    // A session may not send it at all: for anyone but herd and the owner it would be a
    // start without the click that `session.start` keeps.
    for (i, ctx) in [
        Some(Ctx {
            pane: Some(pane.clone()),
            session: Some(planner.clone()),
            ..Ctx::default()
        }),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        let v = socket_submit(
            &r,
            ctx,
            &format!("c_a18notyours00000{i:03}"),
            "dispatch.next",
            json!({"item": "demo/c"}),
        )
        .await;
        assert_eq!(v["result"]["command"]["status"], "refused", "{v}");
        assert_eq!(v["result"]["command"]["reason"], "not_allowed", "{v}");
    }
    // Whoever asked first: the owner's own dispatch of `c` is held while herd is paused, the
    // planner then starts `c`, and the held dispatch is refused when it would run.
    let paused = owner_submit(&mut r, "c_a18pause0000000001", "policy.pause", json!({})).await;
    assert!(paused.get("result").is_some(), "{paused}");
    let held = owner_submit(
        &mut r,
        "c_a18ownerc000000001",
        "dispatch.next",
        json!({"item": "demo/c"}),
    )
    .await;
    assert_eq!(held["result"]["command"]["status"], "suggested", "{held}");
    let resumed = owner_submit(&mut r, "c_a18resume000000001", "policy.resume", json!({})).await;
    assert!(resumed.get("result").is_some(), "{resumed}");
    let out = r
        .herd(Some(&pane), Some(&planner), &["--json", "spawn", "demo/c"])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let spawn_c = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&spawn_c).await;
    started(&r, "demo/c").await;
    let no = r
        .rpc("cmd.approve", json!({"id": "c_a18ownerc000000001"}))
        .await;
    assert_eq!(no["error"]["code"], "precondition", "{no}");
    // herd's own card for `c` was withdrawn when the planner's start came.
    r.until("the card of c is withdrawn", T, || async {
        dispatches(&r, "demo/c")
            .await
            .iter()
            .filter(|c| c.actor_kind == "herdd")
            .all(|c| c.status.as_str() == "dismissed" && c.reason.as_deref() == Some("not_ready"))
    })
    .await;
    // One worker each, started by the planner's two starts.
    assert_eq!(r.requests("agent.start").len(), starts + 2);
    r.shutdown().await;
}

/// `[dispatch]` in `policy.toml`: past the limit `dispatch.next` waits, a higher limit waits
/// for the owner's approval, and a lower one holds at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn past_the_worker_limit_dispatch_waits_and_the_limit_follows_the_profile_rules() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b", "c", "d"], |b| {
        b.set("policy.toml", "levels.\"dispatch.next\"", "auto".into())
            .set("policy.toml", "dispatch.max_workers", 1i64.into())
    })
    .await;
    // `a` waits for nothing, so even at `auto` it is a card: herd starts by itself only what
    // a merge it watched led to. The owner approves it; that is the one worker allowed.
    r.until("the card of a", T, || async {
        !dispatches(&r, "demo/a").await.is_empty()
    })
    .await;
    let card = dispatches(&r, "demo/a").await.remove(0);
    assert_eq!(
        (card.status.as_str(), card.level.as_deref()),
        ("suggested", Some("click")),
        "{card:?}"
    );
    r.approve(&card.id).await;
    let a = started(&r, "demo/a").await;
    merge_a(&r, &hub).await;
    // The worker of a finished item only waits to be closed and takes no room: `b` starts.
    // The others wait without a command, and nothing fails.
    let b = started(&r, "demo/b").await;
    ticks(&r).await;
    assert_eq!(r.session(&a.id).await.state.as_str(), "live");
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert!(dispatches(&r, "demo/c").await.is_empty());
    assert!(dispatches(&r, "demo/d").await.is_empty());
    assert_eq!(r.requests("agent.start").len(), 2);
    // The owner's own dispatch is held by the limit as well.
    let no = owner_submit(
        &mut r,
        "c_a18ownerc000000002",
        "dispatch.next",
        json!({"item": "demo/c"}),
    )
    .await;
    assert_eq!(no["error"]["code"], "precondition", "{no}");
    assert_eq!(no["error"]["detail"]["reason"], "cap", "{no}");
    // A higher limit loosens: it waits for the owner's approval, and until then the old one
    // holds.
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    let two = text.replace("max_workers = 1", "max_workers = 2");
    assert_ne!(two, text, "{text}");
    std::fs::write(&pfile, &two).unwrap();
    approval_waits(&mut r).await;
    ticks(&r).await;
    assert!(dispatches(&r, "demo/c").await.is_empty());
    r.ack_all().await;
    let c = started(&r, "demo/c").await;
    ticks(&r).await;
    assert!(dispatches(&r, "demo/d").await.is_empty());
    assert_eq!(r.requests("agent.start").len(), 3);
    // A lower limit tightens: it holds at once, with no approval. One worker ends, one still
    // runs, and with the limit back at 1 `d` goes on waiting.
    let before = tightenings(&r).await;
    std::fs::write(&pfile, &text).unwrap();
    r.until("the lower limit is installed", T, || async {
        tightenings(&r).await > before
    })
    .await;
    ticks(&r).await;
    close(&mut r, "c_a18closeb000000001", &b.id).await;
    ticks(&r).await;
    assert!(dispatches(&r, "demo/d").await.is_empty());
    // The last one ends: there is room, and `d` starts.
    close(&mut r, "c_a18closec000000001", &c.id).await;
    started(&r, "demo/d").await;
    assert_eq!(r.requests("agent.start").len(), 4);
    r.shutdown().await;
}

/// More cards wait than a lower limit allows, and then a window for new work opens. The mistake
/// this catches: the cards counted against each other, so with no worker running herd started
/// none of them until they expired. It starts as many as the limit allows, oldest first, and
/// the next one when a worker ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cards_past_a_new_limit_start_up_to_the_limit_when_herd_may_run_them() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b", "c", "d"], |b| b).await;
    merge_a(&r, &hub).await;
    r.until("three cards", T, || async {
        for item in ["demo/b", "demo/c", "demo/d"] {
            let all = dispatches(&r, item).await;
            if all.len() != 1 || all[0].status.as_str() != "suggested" {
                return false;
            }
        }
        true
    })
    .await;
    // A lower limit tightens: it holds at once.
    let before = tightenings(&r).await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    let two = text.replace("max_workers = 8", "max_workers = 2");
    assert_ne!(two, text, "{text}");
    std::fs::write(&pfile, &two).unwrap();
    r.until("the limit is installed", T, || async {
        tightenings(&r).await > before
    })
    .await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    let b = started(&r, "demo/b").await;
    started(&r, "demo/c").await;
    ticks(&r).await;
    let d = dispatches(&r, "demo/d").await;
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].status.as_str(), "suggested", "{:?}", d[0]);
    assert_eq!(item_state(&r, "demo/d").await, "todo");
    assert_eq!(r.requests("agent.start").len(), 2);
    // A worker ends: there is room for the one that waited.
    close(&mut r, "c_a18closeb000000002", &b.id).await;
    started(&r, "demo/d").await;
    assert_eq!(r.requests("agent.start").len(), 3);
    r.shutdown().await;
}

/// A note that depends on a key no item has yet, or that gives its dependency in words. The
/// mistake this catches: such a note makes no dependency edge, and an item with no edge read
/// as "waits for nothing", so herd offered to start it (and at `auto` started it) before the
/// item it depends on existed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_note_that_depends_on_what_herd_cannot_see_done_is_not_dispatched() {
    let mut r = ready_with_dispatch().await;
    let plan = r
        .scratch
        .path()
        .join("notes/plans")
        .canonicalize()
        .unwrap()
        .join("Widget Rollout");
    let write = |name: &str, front: &str| {
        std::fs::create_dir_all(&plan).unwrap();
        std::fs::write(plan.join(name), format!("---\n{front}\n---\n")).unwrap();
    };
    write("Widget Rollout.md", "title: Widget Rollout\nslug: wr");
    // The planner writes 3b before 3a, as it may: herd reads each note within the second.
    write(
        "PR 3b - Second.md",
        "title: PR 3b - Second\nid: 3b\nrepo: widgets\ndepends_on: [3a]",
    );
    write(
        "PR 4 - Words.md",
        "title: PR 4 - Words\nid: 4\nrepo: widgets\ndepends_on: after the first PR merges",
    );
    write(
        "PR 1 - Free.md",
        "title: PR 1 - Free\nid: 1\nrepo: widgets\ndepends_on: none",
    );
    // `none` is no dependency: that item gets its card, so the rule has looked at the plan.
    r.until("a card for the free item", T, || async {
        dispatches(&r, "wr/1").await.len() == 1
    })
    .await;
    let free = dispatches(&r, "wr/1").await.remove(0);
    assert_eq!(
        free.params.to_value()["why"],
        "1 waits for nothing; it can start"
    );
    r.until("both notes are items", T, || async {
        item_extra(&r, "wr/3b").await["depends_on_pending"] == json!(["3a"])
            && item_extra(&r, "wr/4").await["depends_on_text"].is_string()
    })
    .await;
    ticks(&r).await;
    assert!(dispatches(&r, "wr/3b").await.is_empty());
    assert!(dispatches(&r, "wr/4").await.is_empty());
    // The owner's own dispatch is told why.
    for (id, item) in [
        ("c_a18ownerdeps00001", "wr/3b"),
        ("c_a18ownerdeps00002", "wr/4"),
    ] {
        let no = owner_submit(&mut r, id, "dispatch.next", json!({"item": item})).await;
        assert_eq!(no["error"]["code"], "precondition", "{no}");
        assert_eq!(no["error"]["detail"]["reason"], "deps", "{no}");
    }
    // 3a gets its note. It is ready; 3b now waits for it as for any dependency.
    write(
        "PR 3a - First.md",
        "title: PR 3a - First\nid: 3a\nrepo: widgets\ndepends_on: none",
    );
    r.until("a card for 3a", T, || async {
        dispatches(&r, "wr/3a").await.len() == 1
    })
    .await;
    r.until("3b depends on 3a", T, || async {
        item_extra(&r, "wr/3b")
            .await
            .get("depends_on_pending")
            .is_none()
    })
    .await;
    let deps = r.d().store().read(|v| v.deps("wr/3b")).await.unwrap();
    assert_eq!(deps.len(), 1, "{deps:?}");
    ticks(&r).await;
    assert!(dispatches(&r, "wr/3b").await.is_empty());
    assert!(r.requests("agent.start").is_empty());
    r.shutdown().await;
}

/// The case the kind is for, with a plan herd reads from notes: the note of 3b says
/// `depends_on: [3a]`, herd watches the pull request of 3a merge, and inside a window for new
/// work it starts 3b by itself. The mistake this catches: the main path holding only for
/// items made with `herd item add`. A dependency that comes from a note must count as one a
/// watched merge can lead from, and reading the notes again on every poll must not count as
/// a change to the item, or 3b would be a card and never a start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_starts_the_item_whose_note_depends_on_the_merged_one() {
    let hub = Arc::new(FakeHub::default());
    hub.pr_12(false);
    let mut r = rig_forge(&hub, false, dispatch_on).await;
    let plan = r
        .scratch
        .path()
        .join("notes/plans")
        .canonicalize()
        .unwrap()
        .join("Widget Rollout");
    std::fs::create_dir_all(&plan).unwrap();
    for (name, front) in [
        ("Widget Rollout.md", "title: Widget Rollout\nslug: wr"),
        (
            "PR 3a - First.md",
            "title: PR 3a - First\nid: 3a\nrepo: example-org/app\ndepends_on: none",
        ),
        (
            "PR 3b - Second.md",
            "title: PR 3b - Second\nid: 3b\nrepo: example-org/app\ndepends_on: [3a]",
        ),
    ] {
        std::fs::write(plan.join(name), format!("---\n{front}\n---\n")).unwrap();
    }
    r.until("3b depends on 3a", T, || async {
        r.d()
            .store()
            .read(|v| v.deps("wr/3b"))
            .await
            .is_ok_and(|deps| deps.len() == 1)
    })
    .await;
    // The worker of 3a opened its pull request and recorded it, and herd reads it as open.
    let out = r.herd(None, None, &["item", "set", "wr/3a", "pr=12"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    r.until("herd has read the open pull request", T, || async {
        r.d()
            .store()
            .read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12"))
            .await
            .is_ok_and(|f| f.is_some_and(|f| f.snapshot.to_value()["state"] == "open"))
    })
    .await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    ticks(&r).await;
    // 3b waits for 3a: nothing is filed for it, window or not.
    assert!(dispatches(&r, "wr/3b").await.is_empty());
    assert!(r.requests("agent.start").is_empty());
    hub.pr_12(true);
    r.until("3a is done", T, || async {
        item_state(&r, "wr/3a").await == "done"
    })
    .await;
    let worker = started(&r, "wr/3b").await;
    let all = dispatches(&r, "wr/3b").await;
    assert_eq!(all.len(), 1, "{all:?}");
    let c = r
        .wait_status(&all[0].id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.level.as_deref(), c.actor_kind.as_str()),
        ("done", Some("auto"), "herdd"),
        "{c:?}"
    );
    assert_eq!(c.params.to_value()["why"], "3a merged; 3b can start");
    assert_eq!(c.session_id.as_deref(), Some(worker.id.as_str()));
    assert_eq!(worker.plan_id.as_deref(), Some("wr"));
    // The notes are read again on every poll: that is no second start and no notice.
    ticks(&r).await;
    assert_eq!(dispatches(&r, "wr/3b").await.len(), 1);
    assert_eq!(r.requests("agent.start").len(), 1);
    assert!(notices_about(&r, "wr/3b").await.is_empty());
    r.shutdown().await;
}

/// A caller who may not send `dispatch.next` sends one for an item just as it becomes ready.
/// The mistake this catches: that refused command counted as the item's one command of the
/// readiness, so herd never filed its own and the item stayed `todo` with no card and no
/// notice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_dispatch_from_another_caller_does_not_use_up_the_card_of_the_item() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    // Paused, herd files nothing, so the other caller is first.
    let paused = owner_submit(&mut r, "c_a18pause0000000002", "policy.pause", json!({})).await;
    assert!(paused.get("result").is_some(), "{paused}");
    merge_a(&r, &hub).await;
    let v = socket_submit(
        &r,
        None,
        "c_a18notyours0000100",
        "dispatch.next",
        json!({"item": "demo/b"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["reason"], "not_allowed", "{v}");
    let resumed = owner_submit(&mut r, "c_a18resume000000002", "policy.resume", json!({})).await;
    assert!(resumed.get("result").is_some(), "{resumed}");
    r.until("herd's own card for b", T, || async {
        dispatches(&r, "demo/b")
            .await
            .iter()
            .any(|c| c.actor_kind == "herdd" && c.status.as_str() == "suggested")
    })
    .await;
    let all = dispatches(&r, "demo/b").await;
    assert_eq!(all.len(), 2, "{all:?}");
    r.shutdown().await;
}

/// The `why` of each `cap` line of the trace stored with a command.
fn cap_lines(c: &Command) -> Vec<String> {
    let trace = c.trace.as_ref().map(|t| t.to_value()).unwrap_or_default();
    trace
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["layer"] == "cap")
        .filter_map(|t| t["why"].as_str().map(str::to_string))
        .collect()
}

/// herdr goes away, and herdd has noticed.
async fn herdr_goes_away(r: &mut Rig) {
    r.fake.stop().await;
    r.until("herdd sees herdr gone", T, || async {
        r.d().herdr() == herdd::HerdrView::Unreachable
    })
    .await;
}

/// herdr is back, and herdd is connected to it again.
async fn herdr_comes_back(r: &mut Rig) {
    r.fake
        .restart()
        .await
        .expect("the fake herdr listens again");
    r.wait_connected().await;
}

/// The mistake this catches: a `[dispatch]` table with no limit meaning "start as many
/// workers as there are ready items". A table that sets no `max_workers` brings cards only:
/// inside a window for new work the item a watched merge led to is a card with an approve
/// button, and the trace says why in a line of its own. `max_workers_per_plan` alone changes
/// nothing. Setting `max_workers` loosens, so it waits for the owner; then herd starts what
/// waited, up to the limit. Taking it out again holds at once, and herd is back to cards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_max_workers_herd_files_cards_and_setting_it_waits_for_the_owner() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig_plain(&hub, &["b", "c"], false, |b| {
        b.set("policy.toml", "dispatch.max_workers_per_plan", 3i64.into())
    })
    .await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(shown["result"]["levels"]["dispatch.next"], "click");
    // `herd policy show` says which ceiling holds it, in its own line.
    let out = r
        .herd(None, None, &["policy", "show", "dispatch.next"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.starts_with("dispatch.next: click\n"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.lines().any(|l| l
            == "  cap: click ([dispatch] sets no max_workers: herd files a card for each \
                item that becomes ready, and starts one by itself only when max_workers is \
                1 or more)"),
        "{}",
        out.stdout
    );
    merge_a(&r, &hub).await;
    for item in ["demo/b", "demo/c"] {
        r.until(&format!("a card for {item}"), T, || async {
            !dispatches(&r, item).await.is_empty()
        })
        .await;
    }
    ticks(&r).await;
    for item in ["demo/b", "demo/c"] {
        let card = assert_click_card(&r, item).await;
        let caps = cap_lines(&card);
        assert_eq!(caps.len(), 1, "{caps:?}");
        assert!(
            caps[0].contains("[dispatch] sets no max_workers"),
            "{caps:?}"
        );
    }
    assert!(r.requests("agent.start").is_empty());
    // `max_workers = 1` is written. It loosens: until the owner approves it, nothing starts.
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let cards_only = std::fs::read_to_string(&pfile).unwrap();
    let one = cards_only.replace(
        "max_workers_per_plan = 3",
        "max_workers = 1\nmax_workers_per_plan = 3",
    );
    assert_ne!(one, cards_only, "{cards_only}");
    std::fs::write(&pfile, &one).unwrap();
    let show = approval_waits(&mut r).await;
    let ack = show["result"]["pending"][0]["command"].as_str().unwrap();
    let diff = r.rpc("ack.diff", json!({"id": ack})).await;
    assert!(
        diff.to_string().contains(
            "sets dispatch.max_workers to 1: herd may start items by itself at the level of \
             dispatch.next, at most 1 worker at once"
        ),
        "the approval says what it lets herd do: {diff}"
    );
    ticks(&r).await;
    assert!(r.requests("agent.start").is_empty());
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    // Approved: herd starts the item that has waited longest, and the limit holds the other.
    r.ack_all().await;
    let b = started(&r, "demo/b").await;
    let all = dispatches(&r, "demo/b").await;
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(
        (all[0].status.as_str(), all[0].reason.as_deref()),
        ("dismissed", Some("superseded")),
        "{:?}",
        all[0]
    );
    let ran = r
        .wait_status(&all[1].id, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(
        (ran.status.as_str(), ran.level.as_deref()),
        ("done", Some("auto")),
        "{ran:?}"
    );
    ticks(&r).await;
    assert_click_card(&r, "demo/c").await;
    assert_eq!(r.requests("agent.start").len(), 1);
    // `max_workers` goes again. That tightens: it holds at once, with no approval.
    let before = tightenings(&r).await;
    std::fs::write(&pfile, &cards_only).unwrap();
    r.until("the removal is installed", T, || async {
        tightenings(&r).await > before
    })
    .await;
    // herdd loads the installed copy a moment after it records the tightening.
    let deadline = std::time::Instant::now() + T;
    loop {
        let shown = r.rpc("policy.show", json!({})).await;
        if shown["result"]["levels"]["dispatch.next"] == "click" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the level is still {shown}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The worker ends. With the limit there would be room for `c` now; without it `c`
    // stays the card it is, and the owner's approve still starts it.
    close(&mut r, "c_a18closeb000000003", &b.id).await;
    ticks(&r).await;
    ticks(&r).await;
    let card = assert_click_card(&r, "demo/c").await;
    assert_eq!(r.requests("agent.start").len(), 1);
    r.approve(&card.id).await;
    started(&r, "demo/c").await;
    assert_eq!(r.requests("agent.start").len(), 2);
    r.shutdown().await;
}

/// herdr is away when the pull request merges. The mistake this catches: filing all the
/// same. At `auto` that was a start that could only fail, a notice, and an answer about the
/// item that kept herd from ever starting it by itself; below `auto`, a card that ran out its
/// hours unseen. herdd files nothing while herdr is not connected, and when herdr is back it
/// files the item once, as if nothing had happened.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn while_herdr_is_away_nothing_is_filed_and_the_item_starts_when_it_is_back() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    herdr_goes_away(&mut r).await;
    // The merge is read from GitHub, which needs no herdr: `a` is done, and `b` is ready.
    merge_a(&r, &hub).await;
    for _ in 0..3 {
        ticks(&r).await;
    }
    let all = dispatches(&r, "demo/b").await;
    assert!(
        all.is_empty(),
        "nothing is filed during the outage: {all:?}"
    );
    assert_eq!(item_state(&r, "demo/b").await, "todo");
    assert!(notices_about(&r, "demo/b").await.is_empty());
    assert!(r.requests("agent.start").is_empty());
    let rows = r.sessions().await;
    assert!(
        rows.iter().all(|s| s.item_id.as_deref() != Some("demo/b")),
        "no start was tried: {rows:?}"
    );
    herdr_comes_back(&mut r).await;
    let worker = started(&r, "demo/b").await;
    let all = dispatches(&r, "demo/b").await;
    assert_eq!(all.len(), 1, "filed once: {all:?}");
    let c = r
        .wait_status(&all[0].id, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.level.as_deref(), c.actor_kind.as_str()),
        ("done", Some("auto"), "herdd"),
        "{c:?}"
    );
    assert_eq!(c.session_id.as_deref(), Some(worker.id.as_str()));
    ticks(&r).await;
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert_eq!(r.requests("agent.start").len(), 1);
    assert!(notices_about(&r, "demo/b").await.is_empty());
    r.shutdown().await;
}

/// herdr goes away between the filing of a card and the owner's click. The mistake this
/// catches: letting the approve through. The start then failed (`herdr_unavailable`), which
/// was final for the item: its one command spent, a notice, and never a start by herd
/// itself again. The check refuses while herdr is not connected, for the card and for the
/// owner's own request alike, so the card stays what it was and nothing is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_approved_while_herdr_is_away_stays_a_card() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| {
        b.set("policy.toml", "levels.\"dispatch.next\"", "click".into())
    })
    .await;
    merge_a(&r, &hub).await;
    r.until("the card", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    let card = assert_click_card(&r, "demo/b").await;
    herdr_goes_away(&mut r).await;
    let no = r.rpc("cmd.approve", json!({"id": card.id})).await;
    assert_eq!(no["error"]["code"], "precondition", "{no}");
    assert_eq!(no["error"]["detail"]["reason"], "herdr_down", "{no}");
    let own = owner_submit(
        &mut r,
        "c_a18ownerdown000001",
        "dispatch.next",
        json!({"item": "demo/b"}),
    )
    .await;
    assert_eq!(own["error"]["code"], "precondition", "{own}");
    assert_eq!(own["error"]["detail"]["reason"], "herdr_down", "{own}");
    ticks(&r).await;
    // The card is untouched, nothing else was stored, and nobody was told anything.
    assert_click_card(&r, "demo/b").await;
    assert!(notices_about(&r, "demo/b").await.is_empty());
    assert!(r.requests("agent.start").is_empty());
    herdr_comes_back(&mut r).await;
    r.approve(&card.id).await;
    let worker = started(&r, "demo/b").await;
    let c = r
        .wait_status(&card.id, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.session_id.as_deref(), Some(worker.id.as_str()));
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// A `wt` stand-in that makes a folder per branch, and can hold a `create` until the test
/// lets it go: the place between a start's intent and its first request to herdr.
struct GatedWorktrees {
    /// The profile's `worktrees_root`, known once the rig is made.
    root: std::sync::OnceLock<std::path::PathBuf>,
    /// Hold the next `create`.
    hold: std::sync::atomic::AtomicBool,
    /// Told when a `create` is held.
    entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    /// Lets the held `create` go.
    release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl herd_exec::Worktrees for GatedWorktrees {
    fn exists(&self, _repo: &str, _branch: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn create(
        &self,
        repo: &str,
        branch: &str,
        _existing: bool,
    ) -> Result<std::path::PathBuf, String> {
        if self.hold.swap(false, std::sync::atomic::Ordering::SeqCst) {
            if let Some(tx) = self.entered.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(30));
            }
        }
        let name = repo.rsplit('/').next().unwrap_or(repo);
        let root = self.root.get().ok_or("no worktrees root")?;
        let p = root.join(name).join(branch.replace('/', "-"));
        std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
        Ok(p)
    }
}

/// herdr goes away after it answered a start's first question and before the start asks for
/// a pane: here while `wt` makes the worktree. The request for the pane never leaves, so
/// the start ends `failed`, reason `herdr_unavailable`. The mistake this catches: counting
/// that as the item's answer, with a notice and no start by herd itself ever after. No agent
/// was started, so it is the outage and not a verdict on the item: no notice, and when herdr
/// is back herd files the item again.
///
/// The `wt` stand-in here answers that no worktree exists, whatever it made, so this story
/// says nothing of the worktree the first try left behind. The stories after it use one
/// that keeps what it made ([`KeptWorktrees`]); `an_outage_after_the_worktree_was_made`
/// is this outage with such a `wt`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_that_could_not_reach_herdr_is_filed_again_when_herdr_is_back() {
    let hub = Arc::new(FakeHub::default());
    hub.pr_12(false);
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let wts = Arc::new(GatedWorktrees {
        root: std::sync::OnceLock::new(),
        hold: std::sync::atomic::AtomicBool::new(false),
        entered: Mutex::new(Some(entered_tx)),
        release: Mutex::new(Some(release_rx)),
    });
    let mut r = rig_forge_with(&hub, false, Some(wts.clone()), |b| {
        dispatch_on(b).set("profile.toml", "git.create", "herd".into())
    })
    .await;
    wts.root
        .set(r.scratch.path().join("worktrees"))
        .expect("set once");
    for args in [
        vec![
            "item",
            "add",
            "demo",
            "a",
            "--kind",
            "pr",
            "--repo",
            "example-org/app",
        ],
        vec!["item", "set", "demo/a", "pr=12"],
        vec![
            "item",
            "add",
            "demo",
            "b",
            "--kind",
            "pr",
            "--repo",
            "example-org/app",
            "--depends-on",
            "a",
        ],
        // The branch is on the item already, so the start changes nothing about the item.
        vec!["item", "set", "demo/b", "branch=example-user/b-work"],
    ] {
        let out = r.herd(None, None, &args).await;
        assert_eq!(out.code, 0, "{args:?}: {out:?}");
    }
    r.until("herd has read the open pull request", T, || async {
        r.d()
            .store()
            .read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12"))
            .await
            .is_ok_and(|f| f.is_some_and(|f| f.snapshot.to_value()["state"] == "open"))
    })
    .await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    wts.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    merge_a(&r, &hub).await;
    // The start of `b` has begun: its intent is stored, and it waits in `wt`.
    tokio::task::spawn_blocking(move || entered.recv_timeout(T))
        .await
        .unwrap()
        .expect("the start of b reached wt");
    let first = dispatches(&r, "demo/b").await.remove(0);
    assert_eq!(first.status.as_str(), "running", "{first:?}");
    herdr_goes_away(&mut r).await;
    release.send(()).unwrap();
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_unavailable")),
        "{c:?}"
    );
    ticks(&r).await;
    // No notice, nothing more filed while herdr is away, and no request reached herdr.
    assert!(notices_about(&r, "demo/b").await.is_empty());
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert_eq!(item_state(&r, "demo/b").await, "todo");
    assert!(r.requests("agent.start").is_empty());
    herdr_comes_back(&mut r).await;
    let worker = started(&r, "demo/b").await;
    let all = dispatches(&r, "demo/b").await;
    assert_eq!(all.len(), 2, "{all:?}");
    let ran = r
        .wait_status(&all[1].id, &["done", "failed", "unknown"], T)
        .await;
    assert_eq!(
        (
            ran.status.as_str(),
            ran.level.as_deref(),
            ran.actor_kind.as_str()
        ),
        ("done", Some("auto"), "herdd"),
        "{ran:?}"
    );
    assert_eq!(ran.session_id.as_deref(), Some(worker.id.as_str()));
    assert!(notices_about(&r, "demo/b").await.is_empty());
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// A `wt` stand-in that keeps what it made, as `wt` does: `exists` answers from it, so a
/// second start of a branch that has a worktree meets `worktree_exists`. While `ask` is
/// set, every `exists` tells the test and waits for its answer: the test looks at the store
/// and decides what happens before herd goes on.
struct KeptWorktrees {
    /// The profile's `worktrees_root`, known once the rig is made.
    root: std::sync::OnceLock<std::path::PathBuf>,
    /// Every worktree made, as (repository, branch), in order.
    made: Mutex<Vec<(String, String)>>,
    /// Tell the test of every `exists`, and wait for it.
    ask: std::sync::atomic::AtomicBool,
    /// Make no worktree: `create` answers as `wt` does for a repository it cannot find.
    refuse: std::sync::atomic::AtomicBool,
    /// Once the next `create` has made its worktree, tell the test and wait for it: the
    /// place between a start's worktree and its request for a pane.
    hold: std::sync::atomic::AtomicBool,
    entered: Mutex<std::sync::mpsc::Sender<()>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl KeptWorktrees {
    /// The stand-in, with the two ends the test keeps: told of an `exists`, and its answer.
    fn new() -> (
        Arc<KeptWorktrees>,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let wts = Arc::new(KeptWorktrees {
            root: std::sync::OnceLock::new(),
            made: Mutex::new(Vec::new()),
            ask: std::sync::atomic::AtomicBool::new(false),
            refuse: std::sync::atomic::AtomicBool::new(false),
            hold: std::sync::atomic::AtomicBool::new(false),
            entered: Mutex::new(entered_tx),
            release: Mutex::new(release_rx),
        });
        (wts, entered, release)
    }

    fn made(&self) -> Vec<(String, String)> {
        self.made.lock().unwrap().clone()
    }
}

impl herd_exec::Worktrees for KeptWorktrees {
    fn exists(&self, repo: &str, branch: &str) -> Result<bool, String> {
        if self.ask.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = self.entered.lock().unwrap().send(());
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30));
        }
        let it = (repo.to_string(), branch.to_string());
        Ok(self.made.lock().unwrap().contains(&it))
    }
    fn create(
        &self,
        repo: &str,
        branch: &str,
        _existing: bool,
    ) -> Result<std::path::PathBuf, String> {
        let name = repo.rsplit('/').next().unwrap_or(repo);
        if self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(format!("not_found: no repository {name}"));
        }
        let root = self.root.get().ok_or("no worktrees root")?;
        let p = root.join(name).join(branch.replace('/', "-"));
        std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
        // A branch that has its worktree gets that one again, as `wt new` answers.
        let it = (repo.to_string(), branch.to_string());
        {
            let mut made = self.made.lock().unwrap();
            if !made.contains(&it) {
                made.push(it);
            }
        }
        if self.hold.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let _ = self.entered.lock().unwrap().send(());
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30));
        }
        Ok(p)
    }
}

/// Waits until the `wt` stand-in tells the test of a call it holds, and gives the listening
/// end back.
async fn told(entered: std::sync::mpsc::Receiver<()>, what: &str) -> std::sync::mpsc::Receiver<()> {
    let (entered, told) = tokio::task::spawn_blocking(move || {
        let told = entered.recv_timeout(T);
        (entered, told)
    })
    .await
    .unwrap();
    assert!(told.is_ok(), "timed out waiting for: {what}");
    entered
}

/// A rig where herd makes the worktrees (`git.create = "herd"`) through `wts`, with the
/// plan `demo`: the `pr` item `a` on `example-org/app#12` (open, and read), and the `pr`
/// item `b` that depends on it, with its branch on it already. A window for new work is
/// open, so herd starts `b` itself once `a` merges.
async fn rig_herd_makes_worktrees(hub: &Arc<FakeHub>, wts: &Arc<KeptWorktrees>) -> Rig {
    rig_herd_makes_worktrees_with(hub, wts, true).await
}

/// As [`rig_herd_makes_worktrees`]. Without `branch_set`, `b` has no branch: the start
/// renders `[git].branch_template` (here the same `example-user/b-work`) and records it on
/// the item.
async fn rig_herd_makes_worktrees_with(
    hub: &Arc<FakeHub>,
    wts: &Arc<KeptWorktrees>,
    branch_set: bool,
) -> Rig {
    let mut r = rig_herd_makes_worktrees_lit(hub, wts, branch_set).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    r
}

/// As [`rig_herd_makes_worktrees_with`], with no window open: `dispatch.next` is at the
/// level of the example `policy.toml` (`suggest`) until the test raises it.
async fn rig_herd_makes_worktrees_lit(
    hub: &Arc<FakeHub>,
    wts: &Arc<KeptWorktrees>,
    branch_set: bool,
) -> Rig {
    hub.pr_12(false);
    let r = rig_forge_with(hub, false, Some(wts.clone()), |b| {
        dispatch_on(b)
            .set("profile.toml", "git.create", "herd".into())
            .set(
                "profile.toml",
                "git.branch_template",
                "{user}/{key}-work".into(),
            )
    })
    .await;
    wts.root
        .set(r.scratch.path().join("worktrees"))
        .expect("set once");
    let mut steps = vec![
        vec![
            "item",
            "add",
            "demo",
            "a",
            "--kind",
            "pr",
            "--repo",
            "example-org/app",
        ],
        vec!["item", "set", "demo/a", "pr=12"],
        vec![
            "item",
            "add",
            "demo",
            "b",
            "--kind",
            "pr",
            "--repo",
            "example-org/app",
            "--depends-on",
            "a",
        ],
    ];
    if branch_set {
        steps.push(vec!["item", "set", "demo/b", "branch=example-user/b-work"]);
    }
    for args in steps {
        let out = r.herd(None, None, &args).await;
        assert_eq!(out.code, 0, "{args:?}: {out:?}");
    }
    r.until("herd has read the open pull request", T, || async {
        r.d()
            .store()
            .read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12"))
            .await
            .is_ok_and(|f| f.is_some_and(|f| f.snapshot.to_value()["state"] == "open"))
    })
    .await;
    r
}

/// The second `dispatch.next` of `b` ran and started its worker, in the one worktree made
/// for it, and herd raised no notice about the item.
async fn b_started_on_its_second_dispatch(r: &Rig, wts: &KeptWorktrees) {
    b_started_on_dispatch(r, wts, 2).await;
}

/// As [`b_started_on_its_second_dispatch`], for the `nth` `dispatch.next` of `b`: the ones
/// before it each met a herdr outage.
async fn b_started_on_dispatch(r: &Rig, wts: &KeptWorktrees, nth: usize) {
    r.until(&format!("dispatch {nth} of b"), T, || async {
        dispatches(r, "demo/b").await.len() >= nth
    })
    .await;
    let all = dispatches(r, "demo/b").await;
    assert_eq!(all.len(), nth, "{all:?}");
    let ran = r
        .wait_status(
            &all[nth - 1].id,
            &["done", "failed", "unknown", "refused"],
            T,
        )
        .await;
    assert_eq!(
        (
            ran.status.as_str(),
            ran.level.as_deref(),
            ran.actor_kind.as_str()
        ),
        ("done", Some("auto"), "herdd"),
        "{ran:?}"
    );
    let worker = started(r, "demo/b").await;
    assert_eq!(ran.session_id.as_deref(), Some(worker.id.as_str()));
    assert_eq!(
        wts.made(),
        [(
            "example-org/app".to_string(),
            "example-user/b-work".to_string()
        )]
    );
    assert!(notices_about(r, "demo/b").await.is_empty());
    assert_eq!(r.requests("agent.start").len(), 1);
}

/// herdr goes away between the moment herd begins a start and the moment the start asks for
/// herdr, with worktrees herd makes itself. The mistake this catches: making the worktree
/// first. The start made it, recorded it, and only then found herdr gone (`failed`,
/// `herdr_unavailable`). That ending is the outage and no answer, so herd filed the item
/// again when herdr was back, and that start was refused: `wt` already had a worktree for
/// the branch (`worktree_exists`), a notice, and nothing more by herd itself. The outage had
/// cost the item its start. herd asks herdr first, so the start that meets the outage
/// leaves nothing behind and the next one runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_before_the_worktree_is_made_costs_the_item_nothing() {
    let hub = Arc::new(FakeHub::default());
    let (wts, mut entered, release) = KeptWorktrees::new();
    let mut r = rig_herd_makes_worktrees(&hub, &wts).await;
    wts.ask.store(true, std::sync::atomic::Ordering::SeqCst);
    merge_a(&r, &hub).await;
    // herd asks `wt` whether the branch has a worktree each time it checks the start: when
    // it files the command (nothing is stored yet), and again when the command begins to
    // run, before its intent. herdr goes away at that second moment, so the checks of the
    // intent pass on what herd knew a moment before, and the start begins.
    let first = loop {
        let (rx, told) = tokio::task::spawn_blocking(move || {
            let told = entered.recv_timeout(T);
            (entered, told)
        })
        .await
        .unwrap();
        entered = rx;
        told.expect("a check of the start of b asked wt");
        match dispatches(&r, "demo/b").await.first() {
            Some(c) => {
                assert_eq!(c.status.as_str(), "approved", "{c:?}");
                let c = c.clone();
                herdr_goes_away(&mut r).await;
                wts.ask.store(false, std::sync::atomic::Ordering::SeqCst);
                release.send(()).unwrap();
                break c;
            }
            None => release.send(()).unwrap(),
        }
    };
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_unavailable")),
        "{c:?}"
    );
    ticks(&r).await;
    // Nothing was left behind, nobody was told anything, and nothing more is filed while
    // herdr is away.
    assert!(wts.made().is_empty(), "{:?}", wts.made());
    assert!(notices_about(&r, "demo/b").await.is_empty());
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert_eq!(item_state(&r, "demo/b").await, "todo");
    herdr_comes_back(&mut r).await;
    b_started_on_its_second_dispatch(&r, &wts).await;
    r.shutdown().await;
}

/// herdr goes away after it answered the start's first question, while `wt` makes the
/// worktree. The start has its worktree and can ask for no pane: it ends `failed`, reason
/// `herdr_unavailable`, the outage and no answer, and leaves the worktree behind. When herdr
/// is back herd files the item again, and that start runs in the worktree the first one
/// made. With `branch_set` the item had its branch; without, the first start rendered it
/// and recorded it on the item.
async fn an_outage_after_the_worktree_was_made(branch_set: bool) {
    let hub = Arc::new(FakeHub::default());
    let (wts, entered, release) = KeptWorktrees::new();
    let mut r = rig_herd_makes_worktrees_with(&hub, &wts, branch_set).await;
    wts.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    merge_a(&r, &hub).await;
    // The start of `b` has begun and made its worktree; it waits in `wt`.
    tokio::task::spawn_blocking(move || entered.recv_timeout(T))
        .await
        .unwrap()
        .expect("the start of b made its worktree");
    let first = dispatches(&r, "demo/b").await.remove(0);
    assert_eq!(
        (first.status.as_str(), first.level.as_deref()),
        ("running", Some("auto")),
        "{first:?}"
    );
    herdr_goes_away(&mut r).await;
    release.send(()).unwrap();
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_unavailable")),
        "{c:?}"
    );
    ticks(&r).await;
    // The worktree is there, nobody was told anything, and nothing more is filed while
    // herdr is away. The branch is on the item: set before, or recorded by this start.
    assert_eq!(wts.made().len(), 1, "{:?}", wts.made());
    let b = r.d().store().read(|v| v.item("demo/b")).await.unwrap();
    assert_eq!(
        b.and_then(|b| b.branch).as_deref(),
        Some("example-user/b-work")
    );
    assert!(notices_about(&r, "demo/b").await.is_empty());
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert_eq!(item_state(&r, "demo/b").await, "todo");
    assert!(r.requests("agent.start").is_empty());
    herdr_comes_back(&mut r).await;
    b_started_on_its_second_dispatch(&r, &wts).await;
    r.shutdown().await;
}

/// The mistake this catches: refusing the next start for the worktree the item's own start
/// left behind. The start that met the outage had made the worktree, and the start herd
/// filed when herdr was back was refused (`worktree_exists`) with a notice, and herd started
/// nothing more: the outage had cost the item its start. A worktree that the item's last
/// start made and never put an agent in is that item's to use.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_after_the_worktree_was_made_costs_the_item_nothing() {
    an_outage_after_the_worktree_was_made(true).await;
}

/// The same outage for an item with no branch: the start rendered one and recorded it on
/// the item before it made the worktree. The mistake this catches: counting herd's own
/// write as a change of the item. It is later than the merge, so the merge no longer led to
/// the item, and the start herd filed when herdr was back waited as a card for a click the
/// owner, who was away, could not give.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_branch_a_start_recorded_before_an_outage_is_no_change_of_the_item() {
    an_outage_after_the_worktree_was_made(false).await;
}

/// Two herdr outages in a row. The first start made its worktree and then could ask for no
/// pane. The start herd filed when herdr was back met the next outage before its worktree
/// step: it ran nowhere and left nothing. The mistake this catches: taking that second start
/// for the item's last one when the third is checked. It has no `worktree` step, so the
/// worktree the first one left counted as someone else's: the third start was refused
/// (`worktree_exists`) with a notice, and herd started nothing more. A start that met an
/// outage before it had a worktree says nothing about the worktree that is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_outage_before_the_worktree_step_costs_the_item_nothing() {
    let hub = Arc::new(FakeHub::default());
    let (wts, entered, release) = KeptWorktrees::new();
    let mut r = rig_herd_makes_worktrees(&hub, &wts).await;
    // The first outage: after the start of `b` made its worktree, while it waits in `wt`.
    wts.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    merge_a(&r, &hub).await;
    let mut entered = told(entered, "the start of b made its worktree").await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    assert_eq!(first.status.as_str(), "running", "{first:?}");
    herdr_goes_away(&mut r).await;
    release.send(()).unwrap();
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_unavailable")),
        "{c:?}"
    );
    assert_eq!(wts.made().len(), 1, "{:?}", wts.made());
    // The second outage: herdr is back, herd files `b` again, and herdr goes away when that
    // command is about to run (the second time its check asks `wt`), before its intent.
    wts.ask.store(true, std::sync::atomic::Ordering::SeqCst);
    herdr_comes_back(&mut r).await;
    let second = loop {
        entered = told(entered, "a check of the second start of b asked wt").await;
        match dispatches(&r, "demo/b").await.get(1) {
            Some(c) => {
                assert_eq!(c.status.as_str(), "approved", "{c:?}");
                let c = c.clone();
                herdr_goes_away(&mut r).await;
                wts.ask.store(false, std::sync::atomic::Ordering::SeqCst);
                release.send(()).unwrap();
                break c;
            }
            None => release.send(()).unwrap(),
        }
    };
    let c = r
        .wait_status(&second.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_unavailable")),
        "{c:?}"
    );
    // This start took no step at all: it is not the one that made the worktree.
    let result = c.result.as_ref().map(|r| r.to_value()).unwrap_or_default();
    assert_eq!(result["steps"], json!([]), "{c:?}");
    ticks(&r).await;
    assert!(notices_about(&r, "demo/b").await.is_empty());
    assert_eq!(dispatches(&r, "demo/b").await.len(), 2);
    assert_eq!(item_state(&r, "demo/b").await, "todo");
    assert!(r.requests("agent.start").is_empty());
    // herdr is back for good: the third start runs in the worktree the first one made.
    herdr_comes_back(&mut r).await;
    b_started_on_dispatch(&r, &wts, 3).await;
    r.shutdown().await;
}

/// herdr goes away after a start made its pane and before it sent `agent.start`: here while
/// herd asks whether the pane's shell is up. When herdr is back it is another herdr
/// lifetime, so the pane is not herd's to act on any more, and no agent was ever started in
/// it. The mistake this catches: ending that start `pane_lost`. That is a failed start like
/// any other, so it was the item's answer: a notice, and herd never filed the item again.
/// The outage had cost the item its start. A pane lost to a herdr that went away before
/// `agent.start` is the outage (`failed`, reason `herdr_unavailable`): no notice, and herd
/// files the item again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_after_the_pane_was_made_costs_the_item_nothing() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    // The first question a start asks about the pane it made is held, and then gets no
    // answer: the start is between its pane and `agent.start` while herdr goes away.
    assert!(r.requests("pane.get").is_empty());
    r.fake.script(
        "pane.get",
        herdr_client::fake::Reply::Delay(
            Duration::from_millis(2500),
            Box::new(herdr_client::fake::Reply::Close),
        ),
    );
    merge_a(&r, &hub).await;
    r.until("the start of b asked about its pane", T, || async {
        !r.requests("pane.get").is_empty()
    })
    .await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    assert_eq!(
        (first.status.as_str(), first.level.as_deref()),
        ("running", Some("auto")),
        "{first:?}"
    );
    herdr_goes_away(&mut r).await;
    herdr_comes_back(&mut r).await;
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_unavailable")),
        "{c:?}"
    );
    // The start had made its pane, and sent nothing to it after herdr came back.
    let result = c.result.as_ref().map(|r| r.to_value()).unwrap_or_default();
    let steps = result["steps"].as_array().cloned().unwrap_or_default();
    assert!(steps.iter().any(|s| s.get("pane").is_some()), "{c:?}");
    assert!(!steps.iter().any(|s| s == "agent.start"), "{c:?}");
    // herd files the item again and that start runs, in a pane of its own.
    let worker = started(&r, "demo/b").await;
    let all = dispatches(&r, "demo/b").await;
    assert_eq!(all.len(), 2, "{all:?}");
    let ran = r
        .wait_status(&all[1].id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (
            ran.status.as_str(),
            ran.level.as_deref(),
            ran.actor_kind.as_str()
        ),
        ("done", Some("auto"), "herdd"),
        "{ran:?}"
    );
    assert_eq!(ran.session_id.as_deref(), Some(worker.id.as_str()));
    let lost = steps.iter().find_map(|s| s["pane"].as_str());
    assert_ne!(worker.pane_id.as_deref(), lost, "{worker:?}");
    assert!(notices_about(&r, "demo/b").await.is_empty());
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// herdr answers `agent_pane_busy` for the pane herd just made, which launches nothing, and
/// goes away before herd can ask again. The mistake this catches: letting the refusal stand
/// as the end of the start (`start_failed`), which is the item's answer, with a notice. herd
/// would have asked again and herdr was gone: the outage, and herd files the item again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_before_herd_asks_again_for_a_busy_pane_costs_the_item_nothing() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    // The refusal comes late, when herdd has seen herdr go.
    r.fake.script(
        "agent.start",
        herdr_client::fake::Reply::Delay(
            Duration::from_millis(2500),
            Box::new(herdr_client::fake::Reply::error(
                "agent_pane_busy",
                "pane busy",
            )),
        ),
    );
    merge_a(&r, &hub).await;
    r.until(
        "the start of b asked herdr to start its agent",
        T,
        || async { !r.requests("agent.start").is_empty() },
    )
    .await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    herdr_goes_away(&mut r).await;
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_unavailable")),
        "{c:?}"
    );
    ticks(&r).await;
    assert!(notices_about(&r, "demo/b").await.is_empty());
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert_eq!(item_state(&r, "demo/b").await, "todo");
    herdr_comes_back(&mut r).await;
    let worker = started(&r, "demo/b").await;
    let all = dispatches(&r, "demo/b").await;
    assert_eq!(all.len(), 2, "{all:?}");
    let ran = r
        .wait_status(&all[1].id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (
            ran.status.as_str(),
            ran.level.as_deref(),
            ran.actor_kind.as_str()
        ),
        ("done", Some("auto"), "herdd"),
        "{ran:?}"
    );
    assert_eq!(ran.session_id.as_deref(), Some(worker.id.as_str()));
    assert!(notices_about(&r, "demo/b").await.is_empty());
    // The one herdr refused, and the one that started the worker.
    assert_eq!(r.requests("agent.start").len(), 2);
    r.shutdown().await;
}

/// herdr answers `agent_pane_busy`, stays connected, and leaves herd's next question about
/// the pane unanswered. The mistake this catches: sending `agent.start` again without herdr
/// having said the pane is still herd's and empty. herd asks no second time: the refusal
/// stands as the start's own failure, with its notice, and nothing is filed again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unanswered_check_of_a_busy_pane_ends_the_asking() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    // The shell wait's question and the last check before `agent.start` pass as usual; the
    // question herd asks after the refusal is taken and never answered.
    for _ in 0..2 {
        r.fake.script(
            "agent.get",
            herdr_client::fake::Reply::error("agent_not_found", "no agent"),
        );
    }
    r.fake.script("agent.get", herdr_client::fake::Reply::Close);
    r.fake.script(
        "agent.start",
        herdr_client::fake::Reply::error("agent_pane_busy", "pane busy"),
    );
    merge_a(&r, &hub).await;
    r.until("the first dispatch of b", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(c.status.as_str(), "failed", "{c:?}");
    assert_ne!(c.reason.as_deref(), Some("herdr_unavailable"), "{c:?}");
    ticks(&r).await;
    assert_eq!(r.requests("agent.start").len(), 1);
    let notices = notices_about(&r, "demo/b").await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    r.shutdown().await;
}

/// A start of `b` that herd made itself met a herdr outage before its `agent.start` was
/// sent, and herdr is away. `first` ends `failed`, reason `herdr_unavailable`, with no
/// notice, nothing more is filed while herdr is away, and no agent was asked for. When herdr
/// is back herd files the item again, and that start runs. Returns `first` as it ended.
async fn the_outage_cost_b_nothing(r: &mut Rig, first: &Command) -> Command {
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_unavailable")),
        "{c:?}"
    );
    ticks(r).await;
    assert!(notices_about(r, "demo/b").await.is_empty());
    assert_eq!(dispatches(r, "demo/b").await.len(), 1);
    assert_eq!(item_state(r, "demo/b").await, "todo");
    assert!(r.requests("agent.start").is_empty());
    herdr_comes_back(r).await;
    let worker = started(r, "demo/b").await;
    let all = dispatches(r, "demo/b").await;
    assert_eq!(all.len(), 2, "{all:?}");
    let ran = r
        .wait_status(&all[1].id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (
            ran.status.as_str(),
            ran.level.as_deref(),
            ran.actor_kind.as_str()
        ),
        ("done", Some("auto"), "herdd"),
        "{ran:?}"
    );
    assert_eq!(ran.session_id.as_deref(), Some(worker.id.as_str()));
    assert!(notices_about(r, "demo/b").await.is_empty());
    assert_eq!(r.requests("agent.start").len(), 1);
    c
}

/// herdr goes away while herd asks, right before `agent.start`, whether the pane it made is
/// still its own: the question is closed without an answer, sooner than herd asks a slow
/// question again. The mistake this catches: ending that start `herdr_error`. That is a
/// failed start like any other, so it was the item's answer: a notice, and herd never filed
/// the item again, though no `agent.start` was ever sent. A question herdr did not answer
/// before `agent.start` is the outage when herdr is gone (`failed`, `herdr_unavailable`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_during_the_last_check_before_agent_start_costs_the_item_nothing() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    // What the pane holds is asked while herd waits for its shell, and answered: no agent.
    // Asked again right before `agent.start`, it is closed a moment later with no answer.
    let asked = r.requests("agent.get").len();
    r.fake.script(
        "agent.get",
        herdr_client::fake::Reply::error("agent_not_found", "no agent"),
    );
    r.fake.script(
        "agent.get",
        herdr_client::fake::Reply::Delay(
            Duration::from_millis(200),
            Box::new(herdr_client::fake::Reply::Close),
        ),
    );
    merge_a(&r, &hub).await;
    r.until(
        "the start of b asked twice what its pane holds",
        T,
        || async { r.requests("agent.get").len() >= asked + 2 },
    )
    .await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    herdr_goes_away(&mut r).await;
    let c = the_outage_cost_b_nothing(&mut r, &first).await;
    // The start had its pane and its shell, and never sent `agent.start`.
    assert!(steps_of(&c).iter().any(|s| s == "shell"), "{c:?}");
    r.shutdown().await;
}

/// The steps a start took, as its command's result lists them.
fn steps_of(c: &Command) -> Vec<Value> {
    let result = c.result.as_ref().map(|r| r.to_value()).unwrap_or_default();
    result["steps"].as_array().cloned().unwrap_or_default()
}

/// The same outage with worktrees herd makes itself: the start that met it had made its
/// worktree and its pane. The mistake this catches: the worktree in the way of the start
/// herd files when herdr is back (`worktree_exists`, a notice, and nothing more by herd).
/// Wherever before `agent.start` the outage lands, the start ends the one way
/// (`herdr_unavailable`, with its steps), and the item's next start runs in that worktree.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_during_the_last_check_leaves_a_worktree_the_next_start_uses() {
    let hub = Arc::new(FakeHub::default());
    let (wts, _entered, _release) = KeptWorktrees::new();
    let mut r = rig_herd_makes_worktrees(&hub, &wts).await;
    let asked = r.requests("agent.get").len();
    r.fake.script(
        "agent.get",
        herdr_client::fake::Reply::error("agent_not_found", "no agent"),
    );
    r.fake.script(
        "agent.get",
        herdr_client::fake::Reply::Delay(
            Duration::from_millis(200),
            Box::new(herdr_client::fake::Reply::Close),
        ),
    );
    merge_a(&r, &hub).await;
    r.until(
        "the start of b asked twice what its pane holds",
        T,
        || async { r.requests("agent.get").len() >= asked + 2 },
    )
    .await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    herdr_goes_away(&mut r).await;
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_unavailable")),
        "{c:?}"
    );
    let steps = steps_of(&c);
    assert!(steps.iter().any(|s| s == "worktree"), "{c:?}");
    assert!(steps.iter().any(|s| s == "shell"), "{c:?}");
    ticks(&r).await;
    assert_eq!(wts.made().len(), 1, "{:?}", wts.made());
    assert!(notices_about(&r, "demo/b").await.is_empty());
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert!(r.requests("agent.start").is_empty());
    herdr_comes_back(&mut r).await;
    b_started_on_its_second_dispatch(&r, &wts).await;
    r.shutdown().await;
}

/// herdr goes away while herd waits for the shell of the pane it made: the question about
/// the pane's processes is held past the time herd gives a shell to come up, and then gets
/// no answer. The mistake this catches: ending that start `no_shell`, which says the pane
/// never had a shell, is the item's answer, and raises a notice. herd saw no shell because
/// herdr was gone: the outage, and herd files the item again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_while_herd_waits_for_the_shell_costs_the_item_nothing() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    r.fake.script(
        "pane.process_info",
        herdr_client::fake::Reply::Delay(
            Duration::from_millis(2500),
            Box::new(herdr_client::fake::Reply::Close),
        ),
    );
    merge_a(&r, &hub).await;
    r.until(
        "the start of b asked for its pane's processes",
        T,
        || async { !r.requests("pane.process_info").is_empty() },
    )
    .await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    herdr_goes_away(&mut r).await;
    let c = the_outage_cost_b_nothing(&mut r, &first).await;
    let steps = steps_of(&c);
    assert!(steps.iter().any(|s| s.get("pane").is_some()), "{c:?}");
    assert!(!steps.iter().any(|s| s == "shell"), "{c:?}");
    r.shutdown().await;
}

/// herdr goes away while herd asks it for the start's pane: the request is closed with no
/// answer. The mistake this catches: ending that start `unknown`, which herd never tries
/// again by itself, so the outage cost the item its start. No `agent.start` was sent, and
/// whatever that herdr made is no pane of herd's once herdr is gone: the outage, and herd
/// files the item again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_while_herd_asks_for_the_pane_costs_the_item_nothing() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    r.fake.script(
        "workspace.create",
        herdr_client::fake::Reply::Delay(
            Duration::from_millis(200),
            Box::new(herdr_client::fake::Reply::Close),
        ),
    );
    merge_a(&r, &hub).await;
    r.until("the start of b asked for its pane", T, || async {
        !r.requests("workspace.create").is_empty()
    })
    .await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    herdr_goes_away(&mut r).await;
    let c = the_outage_cost_b_nothing(&mut r, &first).await;
    assert!(
        !steps_of(&c).iter().any(|s| s.get("pane").is_some()),
        "{c:?}"
    );
    r.shutdown().await;
}

/// herdr restarts while herd waits for the shell of the pane it made. The herdr that comes
/// back gives every pane a new terminal, so the pane is not herd's to act on, and no agent
/// was started in it. The mistake this catches: a notice and no second start (`pane_lost`,
/// `no_shell`). A restart before `agent.start` is the outage, and herd files the item
/// again: its worker starts in a pane of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_herdr_restart_while_herd_waits_for_the_shell_costs_the_item_nothing() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    r.fake.script(
        "pane.process_info",
        herdr_client::fake::Reply::Delay(
            Duration::from_millis(1000),
            Box::new(herdr_client::fake::Reply::Close),
        ),
    );
    merge_a(&r, &hub).await;
    r.until(
        "the start of b asked for its pane's processes",
        T,
        || async { !r.requests("pane.process_info").is_empty() },
    )
    .await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    herdr_goes_away(&mut r).await;
    r.fake
        .restart_like_herdr()
        .await
        .expect("the fake herdr restarts");
    r.wait_connected().await;
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_unavailable")),
        "{c:?}"
    );
    let steps = steps_of(&c);
    let lost = steps.iter().find_map(|s| s["pane"].as_str());
    assert!(lost.is_some(), "{c:?}");
    let worker = started(&r, "demo/b").await;
    let all = dispatches(&r, "demo/b").await;
    assert_eq!(all.len(), 2, "{all:?}");
    let ran = r
        .wait_status(&all[1].id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (ran.status.as_str(), ran.level.as_deref()),
        ("done", Some("auto")),
        "{ran:?}"
    );
    assert_eq!(ran.session_id.as_deref(), Some(worker.id.as_str()));
    assert_ne!(worker.pane_id.as_deref(), lost, "{worker:?}");
    assert!(notices_about(&r, "demo/b").await.is_empty());
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// herdr is there and stays connected, and leaves the last check before `agent.start`
/// without an answer. The mistake this catches: taking every question herdr did not answer
/// for an outage, and filing the item again and again against a herdr that is there. herdd
/// reads herdr again and still holds the connection it had, so the failure is the start's
/// own (`herdr_error`): one notice about the item, and herd files nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_herdr_leaves_unanswered_while_it_is_there_is_the_starts_own_failure() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    r.fake.script(
        "agent.get",
        herdr_client::fake::Reply::error("agent_not_found", "no agent"),
    );
    r.fake.script("agent.get", herdr_client::fake::Reply::Close);
    merge_a(&r, &hub).await;
    r.until("the first dispatch of b", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_error")),
        "{c:?}"
    );
    ticks(&r).await;
    let notices = notices_about(&r, "demo/b").await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("herdr_error"), "{notices:?}");
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert!(r.requests("agent.start").is_empty());
    r.shutdown().await;
}

/// herdr is there and stays connected, takes the request for the start's pane and never
/// answers it. The mistake this catches: filing the item again. herd cannot say whether
/// that herdr made the pane, and herdr is still there to hold it: the start ends `unknown`
/// as before, and herd starts nothing more for the item by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_for_the_pane_herdr_never_answers_while_it_is_there_ends_unknown() {
    let hub = Arc::new(FakeHub::default());
    let mut r = rig(&hub, &["b"], |b| b).await;
    away(&mut r, &["away", "--for", "2h", "--new-work"]).await;
    r.fake
        .script("workspace.create", herdr_client::fake::Reply::Close);
    merge_a(&r, &hub).await;
    r.until("the first dispatch of b", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(c.status.as_str(), "unknown", "{c:?}");
    ticks(&r).await;
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    assert!(r.requests("agent.start").is_empty());
    r.shutdown().await;
}

/// A lane for the plan's `pr` items whose dark light raises `dispatch.next`.
const DARK_PRS_LANE: &str = r#"
[[lane]]
name = "prs"
match = { kind = "pr" }
dark = { "dispatch.next" = "auto" }
max_hours = 8
"#;

/// The owner forces an item Lit when herd has approved its start under the lane's switch
/// and not yet begun it. The mistakes this catches: starting the worker all the same, and
/// leaving the item without a start once the hold is lifted. The start goes back to wait as
/// a card that says its item was forced Lit, and nothing starts. When the owner lifts the
/// hold under the live switch, herd withdraws that card and files the item again as a
/// command it may run itself: the worker starts with no other click (profile.md section 3,
/// "Lanes").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hold_sends_back_the_start_herd_approved_and_lifting_it_starts_the_worker() {
    let hub = Arc::new(FakeHub::default());
    let (wts, mut entered, release) = KeptWorktrees::new();
    let mut r = rig_herd_makes_worktrees_lit(&hub, &wts, true).await;
    switch_dark(&mut r, DARK_PRS_LANE, "prs").await;
    wts.ask.store(true, std::sync::atomic::Ordering::SeqCst);
    merge_a(&r, &hub).await;
    // The second time a check of the start asks `wt`, the command is approved and about to
    // run: the hold is made then, before the start's intent.
    let first = loop {
        entered = told(entered, "a check of the start of b asked wt").await;
        match dispatches(&r, "demo/b").await.first() {
            Some(c) => {
                assert_eq!(
                    (c.status.as_str(), c.level.as_deref()),
                    ("approved", Some("auto")),
                    "{c:?}"
                );
                let c = c.clone();
                let held = owner_submit(
                    &mut r,
                    "c_a18forceb000000001",
                    "lit.force",
                    json!({"item": "demo/b", "reason": "a look first"}),
                )
                .await;
                assert_eq!(held["result"]["command"]["status"], "done", "{held}");
                wts.ask.store(false, std::sync::atomic::Ordering::SeqCst);
                release.send(()).unwrap();
                break c;
            }
            None => release.send(()).unwrap(),
        }
    };
    let back = r
        .wait_status(
            &first.id,
            &["suggested", "running", "done", "failed", "refused"],
            T,
        )
        .await;
    assert_eq!(
        (
            back.status.as_str(),
            back.level.as_deref(),
            back.reason.as_deref()
        ),
        (
            "suggested",
            Some("suggest"),
            Some("its level fell from auto to suggest before herd acted: its item was forced Lit")
        ),
        "{back:?}"
    );
    // It stays there while the hold is on the item, and nothing was started or made.
    ticks(&r).await;
    let all = dispatches(&r, "demo/b").await;
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].status.as_str(), "suggested", "{all:?}");
    assert_eq!(item_state(&r, "demo/b").await, "todo");
    assert!(wts.made().is_empty(), "{:?}", wts.made());
    assert!(r.requests("agent.start").is_empty());
    // The owner lifts the hold. The lane is still dark.
    let cleared = owner_submit(
        &mut r,
        "c_a18clearb000000001",
        "lit.clear",
        json!({"item": "demo/b"}),
    )
    .await;
    assert_eq!(cleared["result"]["command"]["status"], "done", "{cleared}");
    let worker = started(&r, "demo/b").await;
    let all = dispatches(&r, "demo/b").await;
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(
        (all[0].status.as_str(), all[0].reason.as_deref()),
        ("dismissed", Some("superseded")),
        "{:?}",
        all[0]
    );
    let ran = r
        .wait_status(&all[1].id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (
            ran.status.as_str(),
            ran.level.as_deref(),
            ran.actor_kind.as_str(),
            ran.approved_by.as_deref()
        ),
        ("done", Some("auto"), "herdd", Some("herd")),
        "{ran:?}"
    );
    assert_eq!(ran.session_id.as_deref(), Some(worker.id.as_str()));
    assert_eq!(r.requests("agent.start").len(), 1);
    r.shutdown().await;
}

/// herdd holds herdr for connected, and herdr does not answer: it closes the connection of
/// the start's first request. The mistake this catches: learning that from the request for
/// the pane, after the worktree was made. Before it makes a worktree, a start sends one
/// request that changes nothing (`ping`). No answer to it is the outage (`failed`,
/// `herdr_unavailable`): no worktree, no notice, and herd files the item again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_herdr_that_does_not_answer_is_found_before_the_worktree_is_made() {
    let hub = Arc::new(FakeHub::default());
    let (wts, _entered, _release) = KeptWorktrees::new();
    let mut r = rig_herd_makes_worktrees(&hub, &wts).await;
    // herdd itself asked once, when it connected.
    let asked = r.requests("ping").len();
    r.fake.script("ping", herdr_client::fake::Reply::Close);
    merge_a(&r, &hub).await;
    r.until("the first dispatch of b", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    let first = dispatches(&r, "demo/b").await.remove(0);
    let c = r
        .wait_status(&first.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("herdr_unavailable")),
        "{c:?}"
    );
    // herdr answers the next start, and that one makes the worktree.
    b_started_on_its_second_dispatch(&r, &wts).await;
    assert_eq!(r.requests("ping").len(), asked + 2, "one for each start");
    r.shutdown().await;
}

/// A start herd made itself fails with something of its own to say: here `wt` makes no
/// worktree. The mistake this catches: two notices for the one failure, one about the item
/// (which start, and what herd does next) and one about the session (why). The owner reads
/// one notice, about the item, that says both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_herd_made_itself_that_makes_no_worktree_raises_one_notice() {
    let hub = Arc::new(FakeHub::default());
    let (wts, _entered, _release) = KeptWorktrees::new();
    let mut r = rig_herd_makes_worktrees(&hub, &wts).await;
    wts.refuse.store(true, std::sync::atomic::Ordering::SeqCst);
    // Notices from before the start (the window that was opened) are not counted.
    let before = r
        .events()
        .await
        .iter()
        .filter(|e| e.kind == "notice.raised")
        .count();
    merge_a(&r, &hub).await;
    r.until("the dispatch of b", T, || async {
        !dispatches(&r, "demo/b").await.is_empty()
    })
    .await;
    let c = dispatches(&r, "demo/b").await.remove(0);
    let c = r
        .wait_status(&c.id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("worktree")),
        "{c:?}"
    );
    ticks(&r).await;
    let session = c.session_id.clone().expect("the start's session");
    let raised: Vec<_> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .skip(before)
        .collect();
    assert_eq!(raised.len(), 1, "{raised:?}");
    let payload = raised[0].payload.to_value();
    assert_eq!(payload["kind"], "dispatch", "{payload}");
    assert_eq!(
        payload["text"],
        format!(
            "the start herd made for demo/b failed: dispatch.next {} (worktree). herd does \
             not file it again while the item stays ready; look at its pane if one opened, \
             or start it yourself with herd spawn. session {session}: no worktree: \
             not_found: no repository app",
            c.id
        )
    );
    assert_eq!(raised[0].item_id.as_deref(), Some("demo/b"));
    assert_eq!(raised[0].session_id.as_deref(), Some(session.as_str()));
    assert!(wts.made().is_empty());
    assert_eq!(dispatches(&r, "demo/b").await.len(), 1);
    r.shutdown().await;
}

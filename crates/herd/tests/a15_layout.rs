//! The owner's layout: one tab per plan in herd's workspace, the planner
//! first and top-left, workers split in by size until a pane would drop under `[layout]
//! min_cols` x `min_rows`, overflow tabs right after the plan's, an "Ad hoc" tab for sessions
//! with no plan, panes named for their plan and PR, even shares when a worker closes, and
//! `herd layout tidy` for what is open already. On the fake herdr, whose tabs are 200 x 50
//! cells unless a test sets another size.

mod common;

use std::time::Duration;

use common::*;
use herd_store::model::{ItemPatch, Origin};
use serde_json::Value;

/// The tab and rectangle (x, y, width, height) of a pane, from the fake's model.
fn rect_of(r: &Rig, pane: &str) -> (String, (u32, u32, u32, u32)) {
    r.fake.with_model(|m| {
        let snap = m.snapshot();
        let tab = snap
            .panes
            .items
            .iter()
            .find(|p| p.pane_id == pane)
            .unwrap_or_else(|| panic!("no pane {pane}"))
            .tab_id
            .clone();
        let l = snap.layouts.items.iter().find(|l| l.tab_id == tab).unwrap();
        let p = l.panes.iter().find(|p| p.pane_id == pane).unwrap();
        (tab, (p.rect.x, p.rect.y, p.rect.width, p.rect.height))
    })
}

fn workspace_of(r: &Rig, pane: &str) -> String {
    r.fake.with_model(|m| {
        m.snapshot()
            .panes
            .items
            .iter()
            .find(|p| p.pane_id == pane)
            .unwrap()
            .workspace_id
            .clone()
    })
}

/// The labels of a workspace's tabs, in herdr's order.
fn tab_labels(r: &Rig, ws: &str) -> Vec<String> {
    r.fake.with_model(|m| {
        m.snapshot()
            .tabs
            .items
            .iter()
            .filter(|t| t.workspace_id == ws)
            .map(|t| t.label.clone())
            .collect()
    })
}

/// The name a pane has in herdr.
fn label(r: &Rig, pane: &str) -> Option<String> {
    r.fake.with_model(|m| {
        m.snapshot()
            .panes
            .items
            .iter()
            .find(|p| p.pane_id == pane)
            .and_then(|p| p.label.clone())
    })
}

/// herdd's requests after `from` that change something and name `id` (a pane or a tab).
fn writes_naming(r: &Rig, id: &str, from: usize) -> Vec<String> {
    const LISTING: &[&str] = &[
        "ping",
        "session.snapshot",
        "workspace.list",
        "tab.list",
        "tab.get",
        "agent.list",
        "agent.get",
        "pane.list",
        "pane.get",
        "pane.layout",
        "layout.export",
        "herdr_client.capability_probe",
    ];
    r.fake
        .requests()
        .iter()
        .skip(from)
        .filter(|q| q.id.starts_with("herdd") && !LISTING.contains(&q.method.as_str()))
        .filter(|q| q.params.to_string().contains(&format!("\"{id}\"")))
        .map(|q| format!("{} {}", q.method, q.params))
        .collect()
}

/// herdd's requests after `from` that change something, whatever they name.
fn writes_since(r: &Rig, from: usize) -> Vec<String> {
    let mutating = |m: &str| {
        herdr_client::Method::from_wire(m).is_none_or(herdr_client::Method::is_mutating)
            && m != "herdr_client.capability_probe"
    };
    r.fake
        .requests()
        .iter()
        .skip(from)
        .filter(|q| q.id.starts_with("herdd") && mutating(&q.method))
        .map(|q| format!("{} {}", q.method, q.params))
        .collect()
}

/// `herd item add PLAN KEY` and `herd spawn PLAN/KEY` from `caller` (a planner's pane and
/// session, or a shell), approved; returns the worker's session and pane.
async fn worker(r: &mut Rig, caller: Option<(&str, &str)>, item: &str) -> (String, String) {
    let (plan, key) = item.split_once('/').unwrap();
    let (pane, session) = caller.map_or((None, None), |(p, s)| (Some(p), Some(s)));
    let title = format!("Item {key}");
    let out = r
        .herd(
            pane,
            session,
            &[
                "item", "add", plan, key, "--title", &title, "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    let out = r.herd(pane, session, &["--json", "spawn", item]).await;
    let v = json_of(&out);
    let id = v["command"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("spawn {item}: {out:?}"))
        .to_string();
    if v["command"]["status"] == "suggested" {
        r.approve(&id).await;
    }
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "done", "{item}: {c:?}");
    let sid = c.session_id.unwrap();
    let wpane = r.session(&sid).await.pane_id.unwrap();
    (sid, wpane)
}

/// Gives an item a ticket and a PR number, as the forge and the ticket rule would.
async fn ticket_and_pr(r: &Rig, item: &str, ticket: &str, pr: i64) {
    let (item, ticket) = (item.to_string(), ticket.to_string());
    r.d()
        .store()
        .write(Origin::herdd(), move |tx| {
            tx.set_item(
                &item,
                ItemPatch {
                    ticket: Some(Some(ticket)),
                    pr_number: Some(Some(pr)),
                    ..ItemPatch::default()
                },
            )
        })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a15_workers_split_into_their_plans_tab_until_the_minimum_then_overflow_right_after() {
    let mut r = Rig::ready().await;
    let (planner, ppane) = r.planner().await;
    let ws = workspace_of(&r, &ppane);
    // The planner: herd's workspace, whose first tab gets the plan's title; the pane its name;
    // the planner top-left.
    let created = r.requests("workspace.create");
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].params["label"], "herd");
    assert_eq!(tab_labels(&r, &ws), vec!["Demo plan"]);
    assert_eq!(label(&r, &ppane).as_deref(), Some("Demo plan · planner"));
    let (main, rect) = rect_of(&r, &ppane);
    assert_eq!(rect, (0, 0, 200, 50));

    // 3b splits the planner side by side, with the worker's own environment.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item", "add", "demo", "3b", "--title", "Widget", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    ticket_and_pr(&r, "demo/3b", "ACME-7514", 1201).await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "spawn", "demo/3b"],
        )
        .await;
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let w3b = c.session_id.unwrap();
    let p3b = r.session(&w3b).await.pane_id.unwrap();
    let splits = r.requests("pane.split");
    assert_eq!(splits.len(), 1, "one pane.split");
    assert_eq!(splits[0].params["target_pane_id"], ppane.as_str());
    assert_eq!(splits[0].params["direction"], "right");
    assert_eq!(splits[0].params["focus"], false);
    assert_eq!(splits[0].params["env"]["HERD_SESSION"], w3b.as_str());
    assert!(r.requests("tab.create").is_empty(), "no tab of its own");
    assert_eq!(
        rect_of(&r, &ppane),
        (main.clone(), (0, 0, 100, 50)),
        "the planner keeps the top-left half"
    );
    assert_eq!(rect_of(&r, &p3b), (main.clone(), (100, 0, 100, 50)));
    assert_eq!(
        label(&r, &p3b).as_deref(),
        Some("PR 3b · ACME-7514 · #1201")
    );

    // The owner opens a tab of their own in herd's workspace.
    let (mine, mine_pane) = r.fake.with_model(|m| m.add_tab(&ws, Some("mine")).unwrap());
    let from = r.fake.requests().len();

    // 3c splits 3b, stacked (3b is tall): both stay at least 90 x 20.
    let (_, p3c) = worker(&mut r, Some((&ppane, &planner)), "demo/3c").await;
    let splits = r.requests("pane.split");
    assert_eq!(splits.len(), 2);
    assert_eq!(splits[1].params["target_pane_id"], p3b.as_str());
    assert_eq!(splits[1].params["direction"], "down");
    assert_eq!(rect_of(&r, &p3b).1, (100, 0, 100, 25));
    assert_eq!(rect_of(&r, &p3c), (main.clone(), (100, 25, 100, 25)));
    assert_eq!(label(&r, &p3c).as_deref(), Some("PR 3c"));

    // 3d: no split leaves every pane at 90 x 20 and the planner keeps its half, so an
    // overflow tab, moved right after the plan's tab (past the owner's).
    let (_, p3d) = worker(&mut r, Some((&ppane, &planner)), "demo/3d").await;
    assert_eq!(r.requests("pane.split").len(), 2);
    let tabs = r.requests("tab.create");
    assert_eq!(tabs.len(), 1, "one tab.create");
    assert_eq!(tabs[0].params["label"], "Demo plan · 2");
    assert_eq!(tabs[0].params["workspace_id"], ws.as_str());
    assert_eq!(r.requests("tab.move").len(), 1, "one tab.move");
    assert_eq!(
        tab_labels(&r, &ws),
        vec!["Demo plan", "Demo plan · 2", "mine"]
    );
    let (over, rect) = rect_of(&r, &p3d);
    assert_eq!(rect, (0, 0, 200, 50));

    // 3e splits 3d in the overflow tab.
    let (w3e, p3e) = worker(&mut r, Some((&ppane, &planner)), "demo/3e").await;
    assert_eq!(rect_of(&r, &p3e), (over.clone(), (100, 0, 100, 50)));
    assert_eq!(r.requests("tab.create").len(), 1);

    // 3d and 3e close: the overflow tab goes with its last pane, and the next worker opens
    // "Demo plan · 2" again right after the plan's tab.
    let w3d = r
        .live_sessions()
        .await
        .into_iter()
        .find(|s| s.pane_id.as_deref() == Some(p3d.as_str()))
        .unwrap()
        .id;
    for w in [&w3d, &w3e] {
        close(&mut r, Some((&ppane, &planner)), w).await;
    }
    assert!(
        !tab_labels(&r, &ws).contains(&"Demo plan · 2".to_string()),
        "{:?}",
        tab_labels(&r, &ws)
    );
    let (_, p3f) = worker(&mut r, Some((&ppane, &planner)), "demo/3f").await;
    assert_eq!(
        tab_labels(&r, &ws),
        vec!["Demo plan", "Demo plan · 2", "mine"]
    );
    assert_ne!(rect_of(&r, &p3f).0, over, "a new tab");

    // Nothing herd sent named the owner's tab or pane.
    for id in [&mine, &mine_pane] {
        let w = writes_naming(&r, id, from);
        assert!(w.is_empty(), "herdd changed the owner's {id}: {w:#?}");
    }
}

/// `herd close SESSION` from `caller`, approved, waited for until done.
async fn close(r: &mut Rig, caller: Option<(&str, &str)>, session: &str) {
    let (pane, s) = caller.map_or((None, None), |(p, s)| (Some(p), Some(s)));
    let sid = session.to_string();
    r.until(
        "resting before the close",
        Duration::from_secs(5),
        || async { r.session(&sid).await.status.is_resting() },
    )
    .await;
    let out = r.herd(pane, s, &["--json", "close", session]).await;
    let v = json_of(&out);
    let id = v["command"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("close: {out:?}"))
        .to_string();
    if v["command"]["status"] == "suggested" {
        r.approve(&id).await;
    }
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a15_workers_spawned_at_once_are_placed_as_one_after_another() {
    // A planner spawns three workers in a row; herd starts them at the same time (the example
    // profile runs a planner's spawn at `auto`). Each start places its pane under one lock and
    // may split a pane whose start still runs, so the tabs come out as if they had started one
    // after another: two splits in the plan's tab, then one overflow tab.
    let mut r = Rig::prepared_example().await;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (planner, ppane) = r.planner().await;
    // Each worker takes a second to become ready, so the three starts overlap.
    r.fake.on_agent_start(herdr_client::fake::LaunchPlan {
        delay: Duration::from_millis(1000),
        ..ready_plan()
    });
    for key in ["3b", "3c", "3d"] {
        let out = r
            .herd(
                Some(&ppane),
                Some(&planner),
                &["item", "add", "demo", key, "--title", "W", "--kind", "task"],
            )
            .await;
        assert_eq!(out.code, 0, "{out:?}");
    }
    let spawns: Vec<_> = ["demo/3b", "demo/3c", "demo/3d"]
        .iter()
        .map(|item| r.herd_bg(Some(&ppane), Some(&planner), &["--json", "spawn", item]))
        .collect();
    for s in spawns {
        let out = s.await.unwrap();
        let id = json_of(&out)["command"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("spawn: {out:?}"))
            .to_string();
        let c = r
            .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(20))
            .await;
        assert_eq!(c.status.as_str(), "done", "{c:?}");
    }
    assert_eq!(r.requests("pane.split").len(), 2, "two splits");
    let tabs = r.requests("tab.create");
    assert_eq!(tabs.len(), 1, "one overflow tab");
    assert_eq!(tabs[0].params["label"], "Demo plan · 2");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a15_max_panes_per_tab_caps_a_tab_before_its_size_does() {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("profile.toml", "layout.max_panes_per_tab", 2.into())
    })
    .await;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (planner, ppane) = r.planner().await;
    let ws = workspace_of(&r, &ppane);
    let (_, p3b) = worker(&mut r, Some((&ppane, &planner)), "demo/3b").await;
    assert_eq!(
        rect_of(&r, &p3b).0,
        rect_of(&r, &ppane).0,
        "3b shares the tab"
    );
    let (_, p3c) = worker(&mut r, Some((&ppane, &planner)), "demo/3c").await;
    assert_ne!(
        rect_of(&r, &p3c).0,
        rect_of(&r, &ppane).0,
        "two panes per tab"
    );
    assert_eq!(tab_labels(&r, &ws), vec!["Demo plan", "Demo plan · 2"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a15_the_planner_comes_first_top_left_and_sessions_with_no_plan_share_an_ad_hoc_tab() {
    let mut r = Rig::ready().await;
    // Workers of the plan start from a shell before herd starts its planner.
    let out = r
        .herd(
            None,
            None,
            &["register", "demo", "--create", "--title", "Demo plan"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let (_, p3b) = worker(&mut r, None, "demo/3b").await;
    let ws = workspace_of(&r, &p3b);
    let (_, p3c) = worker(&mut r, None, "demo/3c").await;
    assert_eq!(rect_of(&r, &p3b).1, (0, 0, 100, 50));
    assert_eq!(rect_of(&r, &p3c).1, (100, 0, 100, 50));
    assert_eq!(tab_labels(&r, &ws), vec!["Demo plan"]);

    // Sessions with no plan: one "Ad hoc" tab, split like a plan's.
    let (_, a1) = worker(&mut r, None, "adhoc/4a").await;
    let (_, a2) = worker(&mut r, None, "adhoc/4b").await;
    let (adhoc, rect) = rect_of(&r, &a1);
    assert_eq!(rect, (0, 0, 100, 50));
    assert_eq!(rect_of(&r, &a2), (adhoc, (100, 0, 100, 50)));
    assert_eq!(tab_labels(&r, &ws), vec!["Demo plan", "Ad hoc"]);
    assert_eq!(label(&r, &a2).as_deref(), Some("PR 4b"));

    // herd starts the planner: the first pane of the plan's first tab, top-left; the
    // workers' tab becomes the plan's second.
    let out = r.herd(None, None, &["--json", "plan", "demo"]).await;
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let ppane = r.session(&c.session_id.unwrap()).await.pane_id.unwrap();
    assert_eq!(workspace_of(&r, &ppane), ws);
    assert_eq!(rect_of(&r, &ppane).1, (0, 0, 200, 50));
    assert_eq!(
        tab_labels(&r, &ws),
        vec!["Demo plan", "Demo plan · 2", "Ad hoc"]
    );
    assert_eq!(label(&r, &ppane).as_deref(), Some("Demo plan · planner"));
}

/// Four ad hoc workers side by side in a 400-column tab (4a | 4c | 4b | 4d), with a pane of
/// the owner's split off 4d when `owners` is set; then 4a closes. Returns the rig, the
/// workers' panes and the owner's pane.
async fn four_then_close_first(owners: bool) -> (Rig, Vec<String>, Option<String>) {
    let mut r = Rig::ready().await;
    r.fake.with_model(|m| m.set_area(400, 50));
    let mut panes = Vec::new();
    let mut sessions = Vec::new();
    for key in ["4a", "4b", "4c", "4d"] {
        let (s, p) = worker(&mut r, None, &format!("adhoc/{key}")).await;
        sessions.push(s);
        panes.push(p);
    }
    assert_eq!(rect_of(&r, &panes[0]).1, (0, 0, 100, 50));
    assert_eq!(rect_of(&r, &panes[2]).1, (100, 0, 100, 50));
    assert_eq!(rect_of(&r, &panes[1]).1, (200, 0, 100, 50));
    assert_eq!(rect_of(&r, &panes[3]).1, (300, 0, 100, 50));
    let theirs = if owners {
        let p = r
            .fake
            .client()
            .pane_split(&herdr_client::PaneSplitParams::new(
                panes[3].clone(),
                herdr_client::SplitDirection::Down,
            ))
            .await
            .unwrap()
            .pane_id;
        Some(p)
    } else {
        None
    };
    close(&mut r, None, &sessions[0]).await;
    (r, panes, theirs)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a15_a_closed_worker_leaves_its_tab_shared_evenly() {
    // 4a closes: herdr gives its room to 4c alone (200 | 100 | 100); herd shares it again.
    let (r, panes, _) = four_then_close_first(false).await;
    let ratios = r.requests("layout.set_split_ratio");
    assert_eq!(ratios.len(), 1, "{ratios:?}");
    assert_eq!(ratios[0].params["path"], serde_json::json!([]));
    let ratio = ratios[0].params["ratio"].as_f64().unwrap();
    assert!((ratio - 1.0 / 3.0).abs() < 1e-6, "{ratio}");
    let widths: Vec<u32> = [&panes[2], &panes[1], &panes[3]]
        .iter()
        .map(|p| rect_of(&r, p).1 .2)
        .collect();
    assert!(
        widths.iter().all(|w| (132..=134).contains(w)),
        "three even columns: {widths:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a15_herd_never_resizes_a_tab_that_holds_a_pane_of_the_owners() {
    // The same close, but the owner split a pane of their own off 4d: the tab stays as herdr
    // leaves it.
    let (r, panes, theirs) = four_then_close_first(true).await;
    assert!(r.requests("layout.set_split_ratio").is_empty());
    assert_eq!(rect_of(&r, &panes[2]).1 .2, 200, "4c keeps 4a's room");
    let theirs = theirs.unwrap();
    assert!(writes_naming(&r, &theirs, 0).is_empty());
}

/// `herd layout tidy` with `args` from a shell; its JSON answer.
async fn tidy(r: &Rig, args: &[&str]) -> Value {
    let mut all = vec!["--json", "layout", "tidy"];
    all.extend_from_slice(args);
    let out = r.herd(None, None, &all).await;
    assert_eq!(out.code, 0, "herd layout tidy {args:?}: {out:?}");
    json_of(&out)
}

/// herdd stops and starts again: it forgets the tabs it made (they were in memory), as when
/// the owner installs a new build.
async fn restart(r: &mut Rig) {
    r.shutdown().await;
    r.start().await;
    r.wait_connected().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a15_tidy_regroups_herds_own_panes_once_and_leaves_the_rest() {
    let mut r = Rig::ready().await;
    let (planner, ppane) = r.planner().await;
    let ws = workspace_of(&r, &ppane);
    // A tab per start, as herd did before this layout: herdd restarts between starts, so it
    // does not know the tabs it made before and opens the plan a new one each time.
    restart(&mut r).await;
    let (_, p3b) = worker(&mut r, Some((&ppane, &planner)), "demo/3b").await;
    restart(&mut r).await;
    let (_, p3c) = worker(&mut r, Some((&ppane, &planner)), "demo/3c").await;
    assert_eq!(
        tab_labels(&r, &ws),
        vec!["Demo plan", "Demo plan", "Demo plan"],
        "one tab per start"
    );
    // The owner's pane in herd's workspace, and one the owner split off 3b's pane.
    let (_, owners) = r.fake.with_model(|m| m.add_tab(&ws, Some("mine")).unwrap());
    let split_off = r
        .fake
        .client()
        .pane_split(&herdr_client::PaneSplitParams::new(
            p3b.clone(),
            herdr_client::SplitDirection::Down,
        ))
        .await
        .unwrap()
        .pane_id;
    restart(&mut r).await;

    // The dry run: the plan, and nothing sent but listings.
    let from = r.fake.requests().len();
    let plan = tidy(&r, &[]).await;
    assert_eq!(
        writes_since(&r, from),
        Vec::<String>::new(),
        "a dry run changes nothing"
    );
    assert_eq!(plan["applied"], false);
    assert_eq!(plan["moves"], 3);
    let g = &plan["workspaces"][0]["groups"][0];
    assert_eq!(g["label"], "Demo plan");
    assert_eq!(g["in_place"], false);
    let tab = &g["tabs"][0];
    assert_eq!(tab["label"], "Demo plan");
    let panes: Vec<&str> = tab["panes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["pane"].as_str().unwrap())
        .collect();
    assert_eq!(panes, vec![ppane.as_str(), p3b.as_str(), p3c.as_str()]);
    assert_eq!(tab["panes"][0]["split"], Value::Null);
    assert_eq!(tab["panes"][1]["split"]["direction"], "right");
    assert_eq!(tab["panes"][2]["split"]["pane"], p3b.as_str());
    assert_eq!(tab["panes"][2]["split"]["direction"], "down");
    let left: Vec<&str> = plan["workspaces"][0]["left_alone"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    assert!(left.contains(&owners.as_str()) && left.contains(&split_off.as_str()));
    // The text form says the same.
    let out = r.herd(None, None, &["layout", "tidy"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    println!("{}", out.stdout);
    assert!(out.stdout.contains("nothing was changed"), "{}", out.stdout);
    assert!(
        out.stdout.contains("Demo plan: moves into 1 tab(s)"),
        "{}",
        out.stdout
    );
    assert!(out.stdout.contains("right of"), "{}", out.stdout);

    // A herd session may not regroup the owner's screen.
    let out = r
        .herd(Some(&ppane), Some(&planner), &["layout", "tidy", "--apply"])
        .await;
    assert_eq!(out.code, 3, "a session is refused: {out:?}");

    // Applied: the planner first and top-left, 3b right of it, 3c under 3b; the tabs herd
    // emptied are gone; the owner's panes did not move.
    let from = r.fake.requests().len();
    let done = tidy(&r, &["--apply"]).await;
    assert_eq!(done["applied"], true);
    assert_eq!(done["moved"], 3, "{done}");
    assert_eq!(done["errors"], serde_json::json!([]), "{done}");
    let (main, rect) = rect_of(&r, &ppane);
    assert_eq!(rect, (0, 0, 100, 50));
    assert_eq!(rect_of(&r, &p3b), (main.clone(), (100, 0, 100, 25)));
    assert_eq!(rect_of(&r, &p3c), (main.clone(), (100, 25, 100, 25)));
    assert_eq!(
        tab_labels(&r, &ws),
        vec!["Demo plan", "mine", "Demo plan"],
        "the tab with the owner's pane stays, the emptied ones closed"
    );
    assert_eq!(rect_of(&r, &split_off).1, (0, 0, 200, 50));
    assert_eq!(label(&r, &ppane).as_deref(), Some("Demo plan · planner"));
    assert_eq!(label(&r, &p3c).as_deref(), Some("PR 3c"));
    for id in [&owners, &split_off] {
        let w = writes_naming(&r, id, from);
        assert!(w.is_empty(), "herdd changed the owner's {id}: {w:#?}");
    }
    let moves = r.requests("pane.move");
    assert_eq!(moves.len(), 3);
    assert_eq!(moves[0].params["destination"]["type"], "new_tab");
    assert_eq!(moves[0].params["destination"]["workspace_id"], ws.as_str());

    // Once is enough: the next run finds the plan in place.
    let again = tidy(&r, &[]).await;
    assert_eq!(
        again["workspaces"][0]["groups"][0]["in_place"], true,
        "{again}"
    );
    assert_eq!(again["moves"], 0);
    assert_eq!(again["renames"], 0);
    // herd now knows the tabs tidy made: the plan's tab is full, so a new worker gets the
    // overflow tab right after it.
    let (_, p3d) = worker(&mut r, Some((&ppane, &planner)), "demo/3d").await;
    assert_eq!(
        tab_labels(&r, &ws),
        vec!["Demo plan", "mine", "Demo plan", "Demo plan · 2"]
    );
    assert_eq!(rect_of(&r, &p3d).1, (0, 0, 200, 50));
}

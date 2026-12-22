//! Every typed method against the fake server: the request the client
//! writes and the result it returns.

use herdr_client::fake::{FakeHerdr, RecordedRequest};
use herdr_client::*;
use serde_json::json;

async fn start() -> (FakeHerdr, Client) {
    let fake = FakeHerdr::start().await.expect("fake server");
    let client = fake.client();
    (fake, client)
}

fn last(fake: &FakeHerdr) -> RecordedRequest {
    fake.requests().pop().expect("a recorded request")
}

/// Adds a second tab with a split so layout calls have something to work on.
/// Returns `(tab_id, first_pane, second_pane)`.
async fn scratch(client: &Client) -> (String, String, String) {
    let created = client
        .tab_create(&TabCreateParams {
            label: Some("scratch".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let second = client
        .pane_split(&PaneSplitParams::new(
            &created.root_pane.pane_id,
            SplitDirection::Right,
        ))
        .await
        .unwrap();
    (
        created.tab.tab_id,
        created.root_pane.pane_id,
        second.pane_id,
    )
}

#[tokio::test]
async fn ping_reports_version_protocol_and_capabilities() {
    let (fake, client) = start().await;
    let pong = client.ping().await.unwrap();
    assert_eq!(pong.version, "0.9.5");
    assert_eq!(pong.protocol, 22);
    let capabilities = pong.capabilities.unwrap();
    assert!(capabilities.live_handoff && capabilities.health_check);
    assert_eq!(capabilities.endpoint_protocol_generation, Some(1));

    let request = last(&fake);
    assert_eq!(request.method, "ping");
    assert_eq!(request.params, json!({}));
    assert_eq!(request.id, "herdr-client:1");
}

#[tokio::test]
async fn session_snapshot_returns_the_whole_session() {
    let (fake, client) = start().await;
    let (tab_id, first, second) = scratch(&client).await;
    fake.with_model(|model| model.add_agent(&first, Some("worker"), "codex", AgentStatus::Blocked));

    let snapshot = client.session_snapshot().await.unwrap();
    assert_eq!(snapshot.version, "0.9.5");
    assert_eq!(snapshot.focused_workspace_id.as_deref(), Some("w1"));
    assert_eq!(snapshot.focused_tab_id.as_deref(), Some("w1:t1"));
    assert_eq!(snapshot.focused_pane_id.as_deref(), Some("w1:p1"));
    assert_eq!(snapshot.workspaces.len(), 1);
    assert_eq!(snapshot.workspaces[0].tab_count, 2);
    assert_eq!(snapshot.workspaces[0].pane_count, 3);
    assert_eq!(snapshot.workspaces[0].agent_status, AgentStatus::Blocked);
    assert_eq!(snapshot.tabs.len(), 2);
    assert_eq!(snapshot.panes.len(), 3);
    assert_eq!(snapshot.agents.len(), 1);
    let layout = snapshot
        .layouts
        .iter()
        .find(|layout| layout.tab_id == tab_id)
        .unwrap();
    assert_eq!(layout.panes.len(), 2);
    assert_eq!(layout.splits.len(), 1);
    assert_eq!(layout.splits[0].direction, SplitDirection::Right);
    let ids: Vec<&str> = layout
        .panes
        .iter()
        .map(|pane| pane.pane_id.as_str())
        .collect();
    assert_eq!(ids, [first.as_str(), second.as_str()]);
    assert_eq!(last(&fake).method, "session.snapshot");
}

#[tokio::test]
async fn agent_list_carries_pane_terminal_kind_status_and_session() {
    let (fake, client) = start().await;
    assert!(client.agent_list().await.unwrap().is_empty());

    fake.with_model(|model| {
        model.add_agent("w1:p1", Some("worker-1"), "claude", AgentStatus::Working)
    });
    client
        .pane_report_agent_session(&PaneReportAgentSessionParams {
            pane_id: "w1:p1".into(),
            source: "herd:claude".into(),
            agent: "claude".into(),
            agent_session_id: Some("0f8b".into()),
            ..Default::default()
        })
        .await
        .unwrap();

    let agents = client.agent_list().await.unwrap();
    assert_eq!(agents.len(), 1);
    let agent = &agents[0];
    assert_eq!(agent.pane_id, "w1:p1");
    assert_eq!(agent.terminal_id, "term_1");
    assert_eq!(agent.workspace_id, "w1");
    assert_eq!(agent.tab_id, "w1:t1");
    assert_eq!(agent.name.as_deref(), Some("worker-1"));
    assert_eq!(agent.agent.as_deref(), Some("claude"));
    assert_eq!(agent.agent_status, AgentStatus::Working);
    let session = agent.agent_session.as_ref().unwrap();
    assert_eq!(session.kind, AgentSessionRefKind::Id);
    assert_eq!(session.value, "0f8b");
    assert_eq!(session.source, "herd:claude");
    assert_eq!(last(&fake).method, "agent.list");
    assert_eq!(last(&fake).params, json!({}));
}

#[tokio::test]
async fn agent_get_resolves_name_pane_and_terminal() {
    let (fake, client) = start().await;
    fake.with_model(|model| model.add_agent("w1:p1", Some("worker-1"), "pi", AgentStatus::Idle));
    for target in ["worker-1", "w1:p1", "term_1"] {
        let agent = client.agent_get(target).await.unwrap();
        assert_eq!(agent.pane_id, "w1:p1", "target {target}");
        assert_eq!(last(&fake).params, json!({ "target": target }));
    }
    let error = client.agent_get("nobody").await.unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::AgentNotFound));
    assert!(error.is_not_found());
}

#[tokio::test]
async fn agent_rename_names_an_agent_by_its_pane_and_takes_the_name_away() {
    let (fake, client) = start().await;
    fake.with_model(|model| {
        model.add_agent("w1:p1", Some("worker-1"), "claude", AgentStatus::Idle);
    });
    let (_, unnamed, _) = scratch(&client).await;
    fake.with_model(|model| model.add_agent(&unnamed, None, "claude", AgentStatus::Idle));
    let rename = |name: Option<&str>| AgentRenameParams {
        target: unnamed.clone(),
        name: name.map(str::to_owned),
    };

    // A name another agent holds is refused, and nothing changes.
    let error = client
        .agent_rename(&rename(Some("worker-1")))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::AgentNameTaken));
    assert_eq!(client.agent_get(&unnamed).await.unwrap().name, None);

    let agent = client.agent_rename(&rename(Some("desk"))).await.unwrap();
    assert_eq!(last(&fake).method, "agent.rename");
    assert_eq!(
        last(&fake).params,
        json!({ "target": unnamed, "name": "desk" })
    );
    assert_eq!(
        (agent.pane_id.as_str(), agent.name.as_deref()),
        (unnamed.as_str(), Some("desk"))
    );
    assert_eq!(client.agent_get("desk").await.unwrap().pane_id, unnamed);
    // Its own name again is no conflict.
    client.agent_rename(&rename(Some("desk"))).await.unwrap();

    // No name takes it away.
    let agent = client.agent_rename(&rename(None)).await.unwrap();
    assert_eq!(last(&fake).params, json!({ "target": unnamed }));
    assert_eq!(agent.name, None);
    assert!(client.agent_get("desk").await.unwrap_err().is_not_found());
}

#[tokio::test]
async fn workspace_tab_and_pane_listing() {
    let (fake, client) = start().await;
    let second_ws = fake.with_model(|model| model.add_workspace("other"));
    scratch(&client).await;

    let workspaces = client.workspace_list().await.unwrap();
    assert_eq!(workspaces.len(), 2);
    assert_eq!(workspaces[0].label, "main");
    assert!(workspaces[0].focused);
    assert_eq!(workspaces[1].workspace_id, second_ws);

    assert_eq!(client.tab_list(None).await.unwrap().len(), 3);
    assert_eq!(last(&fake).params, json!({}));
    let tabs = client.tab_list(Some("w1")).await.unwrap();
    assert_eq!(tabs.len(), 2);
    assert_eq!(last(&fake).params, json!({ "workspace_id": "w1" }));
    assert_eq!(tabs[1].label, "scratch");
    assert_eq!(tabs[1].pane_count, 2);

    let tab = client.tab_get("w1:t2").await.unwrap();
    assert_eq!(tab.workspace_id, "w1");
    assert_eq!(last(&fake).params, json!({ "tab_id": "w1:t2" }));

    assert_eq!(client.pane_list(None).await.unwrap().len(), 4);
    let panes = client.pane_list(Some(&second_ws)).await.unwrap();
    assert_eq!(panes.len(), 1);
    assert_eq!(panes[0].workspace_id, second_ws);
    let pane = client.pane_get("w1:p2").await.unwrap();
    assert_eq!(pane.tab_id, "w1:t2");
    assert_eq!(pane.terminal_id, "term_3");

    let error = client.tab_list(Some("w9")).await.unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::WorkspaceNotFound));
    let error = client.tab_get("w1:t9").await.unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::TabNotFound));
    let error = client.pane_get("w1:p9").await.unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::PaneNotFound));
}

#[tokio::test]
async fn tab_create_rename_and_close() {
    let (fake, client) = start().await;
    let created = client
        .tab_create(&TabCreateParams {
            workspace_id: Some("w1".into()),
            cwd: Some("/home/user/project".into()),
            focus: false,
            label: Some("logs".into()),
            env: [("ROLE".to_owned(), "logs".to_owned())].into(),
        })
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({
            "workspace_id": "w1",
            "cwd": "/home/user/project",
            "focus": false,
            "label": "logs",
            "env": { "ROLE": "logs" },
        })
    );
    assert_eq!(created.tab.label, "logs");
    assert!(!created.tab.focused);
    assert_eq!(created.root_pane.tab_id, created.tab.tab_id);
    assert_eq!(created.root_pane.cwd.as_deref(), Some("/home/user/project"));

    let renamed = client
        .tab_rename(&created.tab.tab_id, "errors")
        .await
        .unwrap();
    assert_eq!(renamed.label, "errors");
    assert_eq!(
        last(&fake).params,
        json!({ "tab_id": created.tab.tab_id, "label": "errors" })
    );

    client.tab_close(&created.tab.tab_id).await.unwrap();
    assert_eq!(last(&fake).method, "tab.close");
    assert_eq!(client.tab_list(None).await.unwrap().len(), 1);
    assert!(client
        .pane_get(&created.root_pane.pane_id)
        .await
        .unwrap_err()
        .is_not_found());
    assert!(client
        .tab_close(&created.tab.tab_id)
        .await
        .unwrap_err()
        .is_not_found());
}

#[tokio::test]
async fn tab_move_uses_herdrs_insert_index_rule() {
    let (fake, client) = start().await;
    for label in ["b", "c"] {
        client
            .tab_create(&TabCreateParams {
                label: Some(label.into()),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    let order = |tabs: Rows<TabInfo>| tabs.into_iter().map(|tab| tab.tab_id).collect::<Vec<_>>();

    // Insert in front of position 3 (the end): the tab becomes last.
    let tabs = client.tab_move("w1:t1", 3).await.unwrap();
    assert_eq!(
        last(&fake).params,
        json!({ "tab_id": "w1:t1", "insert_index": 3 })
    );
    assert_eq!(order(tabs), ["w1:t2", "w1:t3", "w1:t1"]);
    // Ids are stable: the moved tab keeps its id.
    assert_eq!(client.tab_get("w1:t1").await.unwrap().tab_id, "w1:t1");

    let tabs = client.tab_move("w1:t3", 0).await.unwrap();
    assert_eq!(order(tabs), ["w1:t3", "w1:t2", "w1:t1"]);

    // Inserting a tab in front of its own successor moves nothing.
    let tabs = client.tab_move("w1:t3", 1).await.unwrap();
    assert_eq!(order(tabs), ["w1:t3", "w1:t2", "w1:t1"]);

    let error = client.tab_move("w1:t3", 4).await.unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::TabMoveFailed));
    assert!(client
        .tab_move("w1:t9", 0)
        .await
        .unwrap_err()
        .is_not_found());
}

#[tokio::test]
async fn pane_split_layout_export_and_split_ratio() {
    let (fake, client) = start().await;
    let (tab_id, first, second) = scratch(&client).await;
    assert_eq!(
        fake.requests()[1].params,
        json!({ "target_pane_id": first, "direction": "right", "focus": false, "right_click": "herdr" })
    );
    // A nested split below the second pane.
    let third = client
        .pane_split(&PaneSplitParams {
            ratio: Some(0.25),
            ..PaneSplitParams::new(&second, SplitDirection::Down)
        })
        .await
        .unwrap();
    assert_eq!(third.tab_id, tab_id);

    let export = LayoutExportParams {
        tab_id: Some(tab_id.clone()),
        pane_id: None,
    };
    let layout = client.layout_export(&export).await.unwrap();
    assert_eq!(last(&fake).params, json!({ "tab_id": tab_id }));
    assert_eq!(layout.tab_id, tab_id);
    assert_eq!(
        layout.root.pane_ids(),
        [first.as_str(), second.as_str(), third.pane_id.as_str()]
    );
    let splits = layout.root.splits();
    assert_eq!(splits.len(), 2);
    assert_eq!(splits[0].path, Vec::<bool>::new());
    assert_eq!(*splits[0].direction, SplitDirection::Right);
    assert_eq!(splits[1].path, [true]);
    assert_eq!(*splits[1].direction, SplitDirection::Down);
    assert_eq!(splits[1].ratio, 0.25);

    // Set the nested split through its path.
    let params = LayoutSetSplitRatioParams {
        tab_id: Some(tab_id.clone()),
        pane_id: None,
        path: vec![true],
        ratio: 0.6,
    };
    let layout = client.layout_set_split_ratio(&params).await.unwrap();
    assert_eq!(
        last(&fake).params,
        json!({ "tab_id": tab_id, "path": [true], "ratio": 0.6 })
    );
    assert_eq!(layout.root.splits()[1].ratio, 0.6);
    assert_eq!(layout.root.splits()[0].ratio, 0.5);

    // The tab can also be named by one of its panes; herdr clamps the ratio.
    let layout = client
        .layout_set_split_ratio(&LayoutSetSplitRatioParams {
            tab_id: None,
            pane_id: Some(first.clone()),
            path: vec![],
            ratio: 0.99,
        })
        .await
        .unwrap();
    assert_eq!(layout.root.splits()[0].ratio, 0.9);

    let error = client
        .layout_set_split_ratio(&LayoutSetSplitRatioParams {
            path: vec![false],
            ..params.clone()
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::SplitNotFound));
    assert!(error.is_not_found());
    let error = client
        .layout_set_split_ratio(&LayoutSetSplitRatioParams {
            tab_id: Some("w1:t9".into()),
            ..params
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::LayoutNotFound));

    let geometry = client.pane_layout(Some(&first)).await.unwrap();
    assert_eq!(last(&fake).params, json!({ "pane_id": first }));
    assert_eq!(geometry.panes.len(), 3);
    assert_eq!(geometry.area.width, 200);
    assert_eq!(geometry.panes[0].rect.width, 180);
}

#[tokio::test]
async fn pane_swap_explicit_directional_and_refusals() {
    let (fake, client) = start().await;
    let (tab_id, first, second) = scratch(&client).await;
    let export = LayoutExportParams {
        tab_id: Some(tab_id),
        pane_id: None,
    };

    let swap = client
        .pane_swap(&PaneSwapParams::explicit(&first, &second))
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({ "source_pane_id": first, "target_pane_id": second })
    );
    assert!(swap.changed);
    assert_eq!(swap.reason, None);
    let layout = client.layout_export(&export).await.unwrap();
    assert_eq!(layout.root.pane_ids(), [second.as_str(), first.as_str()]);

    // `first` is now on the right; swapping it left restores the order.
    let swap = client
        .pane_swap(&PaneSwapParams::directional(&first, PaneDirection::Left))
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({ "pane_id": first, "direction": "left" })
    );
    assert!(swap.changed);
    assert_eq!(swap.target_pane_id.as_deref(), Some(second.as_str()));
    let layout = client.layout_export(&export).await.unwrap();
    assert_eq!(layout.root.pane_ids(), [first.as_str(), second.as_str()]);

    let cases = [
        (
            PaneSwapParams::explicit(&first, &first),
            PaneSwapReason::SamePane,
        ),
        (
            PaneSwapParams::explicit(&first, "w1:p1"),
            PaneSwapReason::CrossTab,
        ),
        (
            PaneSwapParams::explicit(&first, "w1:p99"),
            PaneSwapReason::NotFound,
        ),
        (
            PaneSwapParams::directional(&first, PaneDirection::Up),
            PaneSwapReason::NoNeighbor,
        ),
    ];
    for (params, reason) in cases {
        let swap = client.pane_swap(&params).await.unwrap();
        assert!(!swap.changed);
        assert_eq!(swap.reason, Some(reason));
    }
    let error = client
        .pane_swap(&PaneSwapParams::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::InvalidPaneSwap));
}

#[tokio::test]
async fn pane_move_to_tab_new_tab_and_new_workspace() {
    let (fake, client) = start().await;
    let (tab_id, first, second) = scratch(&client).await;
    let terminal = client.pane_get(&second).await.unwrap().terminal_id;

    // Into a new tab of the same workspace: the pane id stays.
    let moved = client
        .pane_move(&PaneMoveParams {
            pane_id: second.clone(),
            destination: PaneMoveDestination::NewTab {
                workspace_id: None,
                label: Some("moved".into()),
            },
            focus: false,
        })
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({
            "pane_id": second,
            "destination": { "type": "new_tab", "label": "moved" },
            "focus": false,
        })
    );
    assert!(moved.changed);
    assert_eq!(moved.previous_tab_id, tab_id);
    assert_eq!(moved.pane.pane_id, second);
    assert_eq!(moved.pane.terminal_id, terminal);
    let new_tab = moved.created_tab.unwrap();
    assert_eq!(new_tab.label, "moved");
    assert_eq!(moved.pane.tab_id, new_tab.tab_id);
    assert_eq!(moved.source_layout.unwrap().panes.len(), 1);
    assert_eq!(moved.closed_tab_id, None);

    // Back into the first tab, below `first`; the emptied tab closes.
    let moved = client
        .pane_move(&PaneMoveParams {
            pane_id: second.clone(),
            destination: PaneMoveDestination::Tab {
                tab_id: tab_id.clone(),
                target_pane_id: Some(first.clone()),
                split: SplitDirection::Down,
                ratio: Some(0.3),
            },
            focus: true,
        })
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({
            "pane_id": second,
            "destination": {
                "type": "tab",
                "tab_id": tab_id,
                "target_pane_id": first,
                "split": "down",
                "ratio": 0.3,
            },
            "focus": true,
        })
    );
    assert!(moved.changed);
    assert_eq!(
        moved.closed_tab_id.as_deref(),
        Some(new_tab.tab_id.as_str())
    );
    assert_eq!(moved.target_layout.panes.len(), 2);
    assert_eq!(moved.focused_pane_id, second);
    assert!(moved.source_layout.is_none());

    // Moving into its own tab changes nothing.
    let moved = client
        .pane_move(&PaneMoveParams {
            pane_id: second.clone(),
            destination: PaneMoveDestination::Tab {
                tab_id: tab_id.clone(),
                target_pane_id: None,
                split: SplitDirection::Right,
                ratio: None,
            },
            focus: false,
        })
        .await
        .unwrap();
    assert!(!moved.changed);
    assert_eq!(moved.reason, Some(PaneMoveReason::SameTab));

    // Into a new workspace: a new public pane id, the same terminal.
    let moved = client
        .pane_move(&PaneMoveParams {
            pane_id: second.clone(),
            destination: PaneMoveDestination::NewWorkspace {
                label: Some("side".into()),
                tab_label: None,
            },
            focus: false,
        })
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params["destination"],
        json!({ "type": "new_workspace", "label": "side" })
    );
    assert!(moved.changed);
    assert_eq!(moved.previous_pane_id, second);
    assert_eq!(moved.previous_workspace_id, "w1");
    let workspace = moved.created_workspace.unwrap();
    assert_eq!(workspace.label, "side");
    assert_eq!(moved.pane.workspace_id, workspace.workspace_id);
    assert_ne!(moved.pane.pane_id, second);
    assert_eq!(moved.pane.terminal_id, terminal);
    assert!(client.pane_get(&second).await.unwrap_err().is_not_found());

    // A destination pane that is gone (or in another tab) has its own code
    // in herdr, and counts as "not found" like the others.
    for stale in ["w1:p404", "w1:p1"] {
        let error = client
            .pane_move(&PaneMoveParams {
                pane_id: first.clone(),
                destination: PaneMoveDestination::Tab {
                    tab_id: moved.pane.tab_id.clone(),
                    target_pane_id: Some(stale.into()),
                    split: SplitDirection::Right,
                    ratio: None,
                },
                focus: false,
            })
            .await
            .unwrap_err();
        assert_eq!(
            error.code(),
            Some(&ErrorCode::TargetPaneNotFound),
            "{stale}"
        );
        assert!(error.is_not_found(), "{stale}");
    }
    // Nothing moved.
    assert_eq!(client.pane_get(&first).await.unwrap().tab_id, tab_id);

    let error = client
        .pane_move(&PaneMoveParams {
            pane_id: "w1:p99".into(),
            destination: PaneMoveDestination::NewTab {
                workspace_id: None,
                label: None,
            },
            focus: false,
        })
        .await
        .unwrap_err();
    assert!(error.is_not_found());
}

#[tokio::test]
async fn pane_resize_moves_the_nearest_split() {
    let (fake, client) = start().await;
    let (tab_id, first, _second) = scratch(&client).await;
    let resize = client
        .pane_resize(&PaneResizeParams {
            pane_id: Some(first.clone()),
            direction: PaneDirection::Right,
            amount: Some(0.2),
        })
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({ "pane_id": first, "direction": "right", "amount": 0.2 })
    );
    assert!(resize.changed);
    assert_eq!(resize.reason, None);
    assert_eq!(resize.pane_id, first);
    assert_eq!(resize.layout.tab_id, tab_id);
    assert!((resize.layout.splits[0].ratio - 0.7).abs() < 1e-9);

    // No vertical split in this tab: nothing to resize.
    let resize = client
        .pane_resize(&PaneResizeParams {
            pane_id: Some(first.clone()),
            direction: PaneDirection::Down,
            amount: None,
        })
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({ "pane_id": first, "direction": "down" })
    );
    assert!(!resize.changed);
    assert_eq!(resize.reason, Some(PaneResizeReason::Unchanged));
}

#[tokio::test]
async fn pane_rename_read_and_close() {
    let (fake, client) = start().await;
    let (tab_id, first, second) = scratch(&client).await;

    let pane = client.pane_rename(&first, Some("  editor ")).await.unwrap();
    assert_eq!(
        last(&fake).params,
        json!({ "pane_id": first, "label": "  editor " })
    );
    assert_eq!(pane.label.as_deref(), Some("editor"));
    let pane = client.pane_rename(&first, None).await.unwrap();
    assert_eq!(last(&fake).params, json!({ "pane_id": first }));
    assert_eq!(pane.label, None);

    fake.with_model(|model| model.set_screen(&first, "line 1\nline 2\nline 3"));
    let read = client
        .pane_read(&PaneReadParams::visible(&first))
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({ "pane_id": first, "source": "visible", "format": "text", "strip_ansi": true })
    );
    assert_eq!(read.text, "line 1\nline 2\nline 3");
    assert_eq!(read.pane_id, first);
    assert_eq!(read.tab_id, tab_id);
    assert_eq!(read.source, ReadSource::Visible);
    assert_eq!(read.format, ReadFormat::Text);
    let read = client
        .pane_read(&PaneReadParams::new(&first, ReadSource::RecentUnwrapped).lines(2))
        .await
        .unwrap();
    assert_eq!(last(&fake).params["source"], "recent_unwrapped");
    assert_eq!(last(&fake).params["lines"], 2);
    assert_eq!(read.text, "line 2\nline 3");

    // `pane.focus` moves the focus to the pane; a `done` agent there turns `idle`.
    client.pane_focus(&second).await.unwrap();
    assert_eq!(last(&fake).method, "pane.focus");
    assert_eq!(last(&fake).params, json!({ "pane_id": second }));
    assert!(client.pane_get(&second).await.unwrap().focused);
    assert!(client.pane_focus("w9:p9").await.unwrap_err().is_not_found());
    fake.with_model(|model| {
        assert!(model.add_agent(&first, Some("f"), "claude", AgentStatus::Done));
    });
    client.pane_focus(&first).await.unwrap();
    assert_eq!(
        client.agent_get(&first).await.unwrap().agent_status,
        AgentStatus::Idle
    );
    fake.with_model(|model| model.exit_agent(&first));

    client.pane_close(&second).await.unwrap();
    assert_eq!(last(&fake).params, json!({ "pane_id": second }));
    assert_eq!(client.tab_get(&tab_id).await.unwrap().pane_count, 1);
    // Closing the last pane of a tab closes the tab.
    client.pane_close(&first).await.unwrap();
    assert!(client.tab_get(&tab_id).await.unwrap_err().is_not_found());
    assert!(client.pane_close(&first).await.unwrap_err().is_not_found());
}

/// herdr 0.9.5 answers `pane.focus` with the pane as it is after the focus
/// (`{"type": "pane_info", "pane": {...}}`), not with a bare `ok`. A client that declares
/// `ok` for it fails every focus with `UnexpectedResult`, although herdr did move the
/// focus: that is what this catches.
#[tokio::test]
async fn pane_focus_answers_with_the_focused_pane() {
    let (fake, client) = start().await;
    let (_tab_id, first, second) = scratch(&client).await;

    // What the fake writes on the wire, read without this crate's result types.
    let raw = client
        .call_raw("pane.focus", json!({ "pane_id": first }))
        .await
        .unwrap();
    assert_eq!(raw["type"], "pane_info");
    assert_eq!(raw["pane"]["pane_id"], first);
    assert_eq!(raw["pane"]["focused"], true);

    // The typed call reads that answer and returns the pane.
    let pane = client.pane_focus(&second).await.unwrap();
    assert_eq!(last(&fake).method, "pane.focus");
    assert_eq!(last(&fake).params, json!({ "pane_id": second }));
    assert_eq!(pane.pane_id, second);
    assert!(pane.focused);
    assert!(!client.pane_get(&first).await.unwrap().focused);
}

#[tokio::test]
async fn typing_into_a_pane() {
    let (fake, client) = start().await;
    client.pane_send_text("w1:p1", "echo hello").await.unwrap();
    assert_eq!(last(&fake).method, "pane.send_text");
    assert_eq!(
        last(&fake).params,
        json!({ "pane_id": "w1:p1", "text": "echo hello" })
    );
    // No Enter was added.
    assert_eq!(
        fake.with_model(|model| model.screen("w1:p1").unwrap().to_owned()),
        "echo hello"
    );

    client
        .pane_send_keys("w1:p1", &["enter", "ctrl+c"])
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({ "pane_id": "w1:p1", "keys": ["enter", "ctrl+c"] })
    );

    client
        .pane_send_input(&PaneSendInputParams {
            pane_id: "w1:p1".into(),
            text: "ls".into(),
            keys: vec!["enter".into()],
        })
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({ "pane_id": "w1:p1", "text": "ls", "keys": ["enter"] })
    );
    assert_eq!(
        fake.with_model(|model| model.screen("w1:p1").unwrap().to_owned()),
        "echo hello\nls\n"
    );
    assert_eq!(
        fake.with_model(|model| model.keys("w1:p1").unwrap().to_vec()),
        ["enter", "ctrl+c", "enter"]
    );
    // Empty parts are left out of the request.
    client
        .pane_send_input(&PaneSendInputParams {
            pane_id: "w1:p1".into(),
            text: String::new(),
            keys: vec![],
        })
        .await
        .unwrap();
    assert_eq!(last(&fake).params, json!({ "pane_id": "w1:p1" }));

    assert!(client
        .pane_send_text("w1:p9", "x")
        .await
        .unwrap_err()
        .is_not_found());
}

#[tokio::test]
async fn agent_start_and_its_refusals() {
    let (fake, client) = start().await;
    let params = AgentStartParams {
        name: "worker-1".into(),
        kind: "claude".into(),
        pane_id: "w1:p1".into(),
        args: vec!["--resume".into(), "abc".into()],
        timeout_ms: Some(45_000),
    };
    let started = client.agent_start(&params).await.unwrap();
    assert_eq!(
        last(&fake).params,
        json!({
            "name": "worker-1",
            "kind": "claude",
            "pane_id": "w1:p1",
            "args": ["--resume", "abc"],
            "timeout_ms": 45000,
        })
    );
    assert_eq!(started.argv, ["claude", "--resume", "abc"]);
    assert_eq!(started.agent.name.as_deref(), Some("worker-1"));
    assert_eq!(started.agent.agent.as_deref(), Some("claude"));
    assert_eq!(started.agent.pane_id, "w1:p1");
    assert_eq!(started.agent.terminal_id, "term_1");
    assert!(started.agent.launch_pending);

    let refused = |params: AgentStartParams| {
        let client = client.clone();
        async move {
            client
                .agent_start(&params)
                .await
                .unwrap_err()
                .code()
                .cloned()
        }
    };
    let (tab, _, _) = scratch(&client).await;
    let free_pane = client
        .tab_get(&tab)
        .await
        .map(|_| "w1:p2".to_owned())
        .unwrap();
    assert_eq!(
        refused(AgentStartParams {
            pane_id: free_pane.clone(),
            ..params.clone()
        })
        .await,
        Some(ErrorCode::AgentNameTaken)
    );
    assert_eq!(
        refused(AgentStartParams {
            name: "worker-2".into(),
            ..params.clone()
        })
        .await,
        Some(ErrorCode::AgentPaneBusy)
    );
    assert_eq!(
        refused(AgentStartParams {
            name: "worker-2".into(),
            kind: "emacs".into(),
            pane_id: free_pane.clone(),
            ..params.clone()
        })
        .await,
        Some(ErrorCode::UnsupportedAgentKind)
    );
    assert_eq!(
        refused(AgentStartParams {
            name: "worker-2".into(),
            pane_id: free_pane.clone(),
            timeout_ms: Some(3000),
            ..params.clone()
        })
        .await,
        Some(ErrorCode::InvalidAgentTimeout)
    );
    assert_eq!(
        refused(AgentStartParams {
            name: "worker-2".into(),
            pane_id: "w1:p99".into(),
            ..params.clone()
        })
        .await,
        Some(ErrorCode::AgentPaneNotFound)
    );
    // Optional params are left out when empty.
    client
        .agent_start(&AgentStartParams {
            name: "worker-2".into(),
            kind: "codex".into(),
            pane_id: free_pane.clone(),
            args: vec![],
            timeout_ms: None,
        })
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({ "name": "worker-2", "kind": "codex", "pane_id": free_pane })
    );
}

#[tokio::test]
async fn agent_prompt_types_text_and_reports_refusals() {
    let (fake, client) = start().await;
    fake.with_model(|model| {
        model.add_agent("w1:p1", Some("worker-1"), "claude", AgentStatus::Idle)
    });

    let params = AgentPromptParams {
        target: "worker-1".into(),
        text: "herd next".into(),
        wait: None,
    };
    let agent = client.agent_prompt(&params).await.unwrap();
    assert_eq!(last(&fake).method, "agent.prompt");
    assert_eq!(
        last(&fake).params,
        json!({ "target": "worker-1", "text": "herd next" })
    );
    assert_eq!(agent.pane_id, "w1:p1");
    assert_eq!(
        fake.with_model(|model| model.screen("w1:p1").unwrap().to_owned()),
        "herd next\n"
    );
    assert_eq!(
        client.agent_get("worker-1").await.unwrap().agent_status,
        AgentStatus::Working
    );

    // With a wait: `until` and `timeout_ms` go on the wire.
    client
        .agent_prompt(&AgentPromptParams {
            wait: Some(AgentPromptWait {
                until: vec![AgentStatus::Done, AgentStatus::Blocked],
                timeout_ms: Some(60_000),
            }),
            ..params.clone()
        })
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params["wait"],
        json!({ "until": ["done", "blocked"], "timeout_ms": 60000 })
    );

    // A blocked agent is not typed into.
    fake.set_agent_status("w1:p1", AgentStatus::Blocked);
    let before = fake.with_model(|model| model.screen("w1:p1").unwrap().to_owned());
    let error = client.agent_prompt(&params).await.unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::AgentBlocked));
    assert_eq!(
        fake.with_model(|model| model.screen("w1:p1").unwrap().to_owned()),
        before
    );

    fake.set_agent_status("w1:p1", AgentStatus::Idle);
    let error = client
        .agent_prompt(&AgentPromptParams {
            text: String::new(),
            ..params.clone()
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::EmptyAgentPrompt));
    let error = client
        .agent_prompt(&AgentPromptParams {
            target: "nobody".into(),
            ..params.clone()
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::AgentNotFound));

    // An agent that is still starting is not ready. (By default the fake's
    // agents are ready at once; this plan keeps the start pending.)
    fake.on_agent_start(herdr_client::fake::LaunchPlan {
        delay: std::time::Duration::from_secs(600),
        ..Default::default()
    });
    let (_, pane, _) = scratch(&client).await;
    client
        .agent_start(&AgentStartParams {
            name: "starting".into(),
            kind: "pi".into(),
            pane_id: pane,
            args: vec![],
            timeout_ms: None,
        })
        .await
        .unwrap();
    let error = client
        .agent_prompt(&AgentPromptParams {
            target: "starting".into(),
            ..params
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::AgentNotReady));
}

#[tokio::test]
async fn report_agent_session_and_metadata() {
    let (fake, client) = start().await;
    client
        .pane_report_agent_session(&PaneReportAgentSessionParams {
            pane_id: "w1:p1".into(),
            source: "herd:codex".into(),
            agent: "codex".into(),
            seq: Some(7),
            agent_session_id: None,
            agent_session_path: Some("/home/user/.codex/sessions/1.jsonl".into()),
            session_start_source: Some("resume".into()),
            resume_argv: Some(vec!["codex".into(), "resume".into()]),
        })
        .await
        .unwrap();
    assert_eq!(last(&fake).method, "pane.report_agent_session");
    assert_eq!(
        last(&fake).params,
        json!({
            "pane_id": "w1:p1",
            "source": "herd:codex",
            "agent": "codex",
            "seq": 7,
            "agent_session_path": "/home/user/.codex/sessions/1.jsonl",
            "session_start_source": "resume",
            "resume_argv": ["codex", "resume"],
        })
    );
    let session = client
        .pane_get("w1:p1")
        .await
        .unwrap()
        .agent_session
        .unwrap();
    assert_eq!(session.kind, AgentSessionRefKind::Path);
    assert_eq!(session.value, "/home/user/.codex/sessions/1.jsonl");

    client
        .pane_report_metadata(&PaneReportMetadataParams {
            pane_id: "w1:p1".into(),
            source: "herd:title".into(),
            title: Some("ACME-123 fix login".into()),
            display_agent: Some("Codex: login".into()),
            state_labels: [("working".to_owned(), "fixing".to_owned())].into(),
            tokens: [
                ("item".to_owned(), Some("ACME-123".to_owned())),
                ("stale".to_owned(), None),
            ]
            .into(),
            ttl_ms: Some(3_600_000),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(last(&fake).method, "pane.report_metadata");
    assert_eq!(
        last(&fake).params,
        json!({
            "pane_id": "w1:p1",
            "source": "herd:title",
            "title": "ACME-123 fix login",
            "display_agent": "Codex: login",
            "state_labels": { "working": "fixing" },
            "tokens": { "item": "ACME-123", "stale": null },
            "clear_title": false,
            "clear_display_agent": false,
            "clear_state_labels": false,
            "ttl_ms": 3600000,
        })
    );
    let pane = client.pane_get("w1:p1").await.unwrap();
    assert_eq!(pane.title.as_deref(), Some("ACME-123 fix login"));
    assert_eq!(pane.display_agent.as_deref(), Some("Codex: login"));
    assert_eq!(
        pane.tokens.get("item").map(String::as_str),
        Some("ACME-123")
    );
    assert_eq!(
        pane.state_labels.get("working").map(String::as_str),
        Some("fixing")
    );

    // A null token clears the key; clear_title drops the title.
    client
        .pane_report_metadata(&PaneReportMetadataParams {
            pane_id: "w1:p1".into(),
            source: "herd:title".into(),
            tokens: [("item".to_owned(), None)].into(),
            clear_title: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let pane = client.pane_get("w1:p1").await.unwrap();
    assert!(pane.tokens.is_empty());
    assert_eq!(pane.title, None);

    let error = client
        .pane_report_metadata(&PaneReportMetadataParams {
            pane_id: "w1:p99".into(),
            source: "herd:title".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(error.is_not_found());
}

#[tokio::test]
async fn notification_show() {
    let (fake, client) = start().await;
    let shown = client
        .notification_show(&NotificationShowParams {
            title: "work item ready".into(),
            body: Some("ACME-123".into()),
            position: Some(ToastPosition::TopRight),
            sound: NotificationSound::Request,
        })
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({
            "title": "work item ready",
            "body": "ACME-123",
            "position": "top-right",
            "sound": "request",
        })
    );
    assert!(shown.shown);
    assert_eq!(shown.reason, NotificationShowReason::Shown);
    assert_eq!(fake.with_model(|model| model.notifications().len()), 1);

    // The default sound is not sent.
    client
        .notification_show(&NotificationShowParams {
            title: "plain".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(last(&fake).params, json!({ "title": "plain" }));

    let error = client
        .notification_show(&NotificationShowParams {
            title: "  ".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::InvalidParams));
}

#[tokio::test]
async fn call_raw_reaches_methods_without_a_typed_call() {
    let (fake, client) = start().await;
    let result = client.call_raw("workspace.list", json!({})).await.unwrap();
    assert_eq!(result["type"], "workspace_list");
    assert_eq!(result["workspaces"][0]["workspace_id"], "w1");

    // herdr has this method; the fake does not model it.
    let error = client
        .call_raw("pane.zoom", json!({ "pane_id": "w1:p1" }))
        .await
        .unwrap_err();
    assert_eq!(
        error.code(),
        Some(&ErrorCode::Other("fake_not_implemented".into()))
    );
    assert!(!error.is_unsupported_method());
    assert_eq!(last(&fake).method, "pane.zoom");
}

#[tokio::test]
async fn workspace_create_returns_the_workspace_its_tab_and_root_pane() {
    let (fake, client) = start().await;
    let created = client
        .workspace_create(&WorkspaceCreateParams {
            cwd: Some("/home/user/src/example".into()),
            env: [("HERD_SESSION".to_owned(), "s-1".to_owned())].into(),
            focus: false,
            label: Some("ACME-123".into()),
            source_workspace_id: None,
        })
        .await
        .unwrap();
    assert_eq!(
        last(&fake).params,
        json!({
            "cwd": "/home/user/src/example",
            "env": { "HERD_SESSION": "s-1" },
            "focus": false,
            "label": "ACME-123",
        })
    );
    assert_eq!(created.workspace.workspace_id, "w2");
    assert_eq!(created.workspace.label, "ACME-123");
    assert_eq!(created.workspace.tab_count, 1);
    assert_eq!(created.workspace.pane_count, 1);
    assert!(!created.workspace.focused);
    assert_eq!(created.tab.workspace_id, "w2");
    assert_eq!(created.workspace.active_tab_id, created.tab.tab_id);
    assert_eq!(created.root_pane.pane_id, "w2:p1");
    assert_eq!(created.root_pane.tab_id, created.tab.tab_id);
    assert_eq!(
        created.root_pane.cwd.as_deref(),
        Some("/home/user/src/example")
    );
    // The root pane is a real pane of the session.
    let panes = client.pane_list(Some("w2")).await.unwrap();
    assert_eq!(panes.len(), 1);
    assert_eq!(panes[0], created.root_pane);

    // Smallest params: `focus` is always sent, as for `tab.create`.
    let second = client
        .workspace_create(&WorkspaceCreateParams::default())
        .await
        .unwrap();
    assert_eq!(last(&fake).params, json!({ "focus": false }));
    assert_eq!(second.workspace.label, "3");

    // A source workspace that does not exist.
    let error = client
        .workspace_create(&WorkspaceCreateParams {
            source_workspace_id: Some("w99".into()),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::WorkspaceNotFound));
}

#[tokio::test]
async fn pane_process_info_reports_shell_and_foreground_group() {
    let (fake, client) = start().await;
    let info = client.pane_process_info("w1:p1").await.unwrap();
    assert_eq!(last(&fake).method, "pane.process_info");
    assert_eq!(last(&fake).params, json!({ "pane_id": "w1:p1" }));
    assert_eq!(info.pane_id, "w1:p1");
    let shell = info.shell_pid.unwrap();
    assert_eq!(info.foreground_process_group_id, Some(shell));
    assert!(info.foreground_is_shell());
    assert!(info.tty.as_deref().unwrap().starts_with("/dev/ttys"));
    let leader = info.foreground_group_leader().unwrap();
    assert_eq!(leader.name, "zsh");
    assert_eq!(leader.argv0.as_deref(), Some("-zsh"));

    let error = client.pane_process_info("w1:p99").await.unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::PaneNotFound));
    assert!(error.is_not_found());
}

#[tokio::test]
async fn every_method_has_a_test_in_this_file() {
    // Keeps this file honest when a method is added to the crate.
    let source = include_str!("methods.rs");
    for method in Method::ALL {
        if *method == Method::EventsSubscribe {
            continue; // tests/events.rs
        }
        let call = format!(".{}(", method.as_str().replace('.', "_"));
        assert!(source.contains(&call), "no test calls {call}");
    }
}

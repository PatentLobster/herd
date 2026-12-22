//! Tolerant decoding: a newer (or older) herdr must not break the client.
//!
//! Each test scripts the fake to answer the way a different herdr version
//! might, and calls the typed client.

use herdr_client::fake::{FakeHerdr, Reply};
use herdr_client::*;
use serde_json::{json, Value};

async fn start() -> (FakeHerdr, Client) {
    let fake = FakeHerdr::start().await.expect("fake server");
    let client = fake.client();
    (fake, client)
}

/// The smallest agent row: only the identities.
fn bare_agent() -> Value {
    json!({
        "terminal_id": "term_9",
        "workspace_id": "w1",
        "tab_id": "w1:t1",
        "pane_id": "w1:p1",
    })
}

#[tokio::test]
async fn unknown_fields_are_ignored_at_every_level() {
    let (fake, client) = start().await;
    fake.script(
        "agent.list",
        Reply::Result(json!({
            "type": "agent_list",
            "cursor": "page-2",
            "agents": [{
                "terminal_id": "term_9",
                "workspace_id": "w1",
                "tab_id": "w1:t1",
                "pane_id": "w1:p1",
                "agent_status": "working",
                "focused": true,
                "revision": 3,
                "model": "some-model",
                "cost": { "usd": 1.5, "tokens": [1, 2, 3] },
                "agent_session": {
                    "source": "herdr:claude",
                    "agent": "claude",
                    "kind": "id",
                    "value": "abc",
                    "started_at": 1780000000,
                },
            }],
        })),
    );
    let agents = client.agent_list().await.unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].agent_status, AgentStatus::Working);
    assert_eq!(agents[0].revision, 3);
    assert_eq!(agents[0].agent_session.as_ref().unwrap().value, "abc");

    fake.script(
        "ping",
        Reply::Result(json!({
            "type": "pong",
            "version": "1.4.0",
            "protocol": 31,
            "build": "release",
            "capabilities": {
                "live_handoff": true,
                "detached_server_daemon": true,
                "json_api_generation": 3,
                "methods": ["ping"],
            },
        })),
    );
    let pong = client.ping().await.unwrap();
    assert_eq!(pong.version, "1.4.0");
    assert_eq!(pong.protocol, 31);
    assert!(pong.capabilities.unwrap().live_handoff);
}

#[tokio::test]
async fn unknown_enum_values_decode_to_other() {
    let (fake, client) = start().await;
    let mut agent = bare_agent();
    agent["agent_status"] = json!("hibernating");
    agent["agent_session"] = json!({ "kind": "url", "value": "https://example.invalid/s/1" });
    fake.script(
        "agent.list",
        Reply::Result(json!({ "type": "agent_list", "agents": [agent] })),
    );
    let agents = client.agent_list().await.unwrap();
    assert_eq!(
        agents[0].agent_status,
        AgentStatus::Other("hibernating".into())
    );
    assert!(!agents[0].agent_status.is_known());
    assert_eq!(agents[0].agent_status.as_str(), "hibernating");
    let session = agents[0].agent_session.as_ref().unwrap();
    assert_eq!(session.kind, AgentSessionRefKind::Other("url".into()));
    assert_eq!(session.source, "");

    // An unknown value survives a round trip through the typed value.
    let encoded = serde_json::to_value(&agents[0]).unwrap();
    assert_eq!(encoded["agent_status"], "hibernating");
    assert_eq!(encoded["agent_session"]["kind"], "url");

    fake.script(
        "pane.read",
        Reply::Result(json!({
            "type": "pane_read",
            "read": { "pane_id": "w1:p1", "source": "scrollback", "format": "html", "text": "x" },
        })),
    );
    let read = client
        .pane_read(&PaneReadParams::visible("w1:p1"))
        .await
        .unwrap();
    assert_eq!(read.source, ReadSource::Other("scrollback".into()));
    assert_eq!(read.format, ReadFormat::Other("html".into()));

    fake.script(
        "pane.swap",
        Reply::Result(json!({
            "type": "pane_swap",
            "swap": { "changed": false, "reason": "locked", "layout": { "tab_id": "w1:t1" } },
        })),
    );
    let swap = client
        .pane_swap(&PaneSwapParams::explicit("a", "b"))
        .await
        .unwrap();
    assert_eq!(swap.reason, Some(PaneSwapReason::Other("locked".into())));

    fake.script(
        "notification.show",
        Reply::Result(
            json!({ "type": "notification_show", "shown": false, "reason": "do_not_disturb" }),
        ),
    );
    let shown = client
        .notification_show(&NotificationShowParams {
            title: "t".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        shown.reason,
        NotificationShowReason::Other("do_not_disturb".into())
    );
}

#[tokio::test]
async fn missing_optional_fields_take_defaults() {
    let (fake, client) = start().await;
    fake.script(
        "agent.list",
        Reply::Result(json!({ "type": "agent_list", "agents": [bare_agent()] })),
    );
    let agent = client.agent_list().await.unwrap().remove(0);
    assert_eq!(agent.terminal_id, "term_9");
    assert_eq!(agent.agent_status, AgentStatus::Unknown);
    assert_eq!(agent.name, None);
    assert_eq!(agent.agent, None);
    assert_eq!(agent.agent_session, None);
    assert!(agent.tokens.is_empty() && agent.state_labels.is_empty());
    assert!(!agent.focused && !agent.launch_pending && !agent.interactive_ready);
    assert_eq!((agent.state_change_seq, agent.revision), (0, 0));

    // An older server: ping without capabilities, snapshot without layouts.
    fake.script("ping", Reply::Result(json!({ "type": "pong" })));
    let pong = client.ping().await.unwrap();
    assert_eq!((pong.version.as_str(), pong.protocol), ("", 0));
    assert_eq!(pong.capabilities, None);

    fake.script(
        "session.snapshot",
        Reply::Result(json!({
            "type": "session_snapshot",
            "snapshot": {
                "panes": [{ "pane_id": "w1:p1", "terminal_id": "term_1", "workspace_id": "w1", "tab_id": "w1:t1" }],
            },
        })),
    );
    let snapshot = client.session_snapshot().await.unwrap();
    assert_eq!(snapshot.panes.len(), 1);
    assert_eq!(snapshot.panes[0].agent_status, AgentStatus::Unknown);
    assert!(
        snapshot.workspaces.is_empty() && snapshot.layouts.is_empty() && snapshot.agents.is_empty()
    );
    assert_eq!(snapshot.focused_pane_id, None);

    fake.script(
        "tab.move",
        Reply::Result(
            json!({ "type": "tab_list", "tabs": [{ "tab_id": "w1:t1", "workspace_id": "w1" }] }),
        ),
    );
    let tabs = client.tab_move("w1:t1", 0).await.unwrap();
    assert_eq!(tabs[0].label, "");
    assert_eq!(tabs[0].agent_status, AgentStatus::Unknown);
}

#[tokio::test]
async fn explicit_nulls_count_as_missing() {
    let (fake, client) = start().await;
    let mut agent = bare_agent();
    for field in [
        "name",
        "agent",
        "agent_status",
        "tokens",
        "state_labels",
        "agent_session",
        "focused",
        "state_change_seq",
        "completion_seq",
        "revision",
    ] {
        agent[field] = Value::Null;
    }
    fake.script(
        "agent.list",
        Reply::Result(json!({ "type": "agent_list", "agents": [agent] })),
    );
    let agent = client.agent_list().await.unwrap().remove(0);
    assert_eq!(agent.agent_status, AgentStatus::Unknown);
    assert!(agent.tokens.is_empty());
    assert!(!agent.focused);
    assert_eq!(agent.revision, 0);

    fake.script(
        "workspace.list",
        Reply::Result(json!({ "type": "workspace_list", "workspaces": null })),
    );
    // The list itself is required by the result shape; null is not a list.
    assert!(matches!(
        client.workspace_list().await,
        Err(Error::Decode { .. })
    ));
}

#[tokio::test]
async fn an_unknown_layout_node_does_not_break_the_layout() {
    let (fake, client) = start().await;
    fake.script(
        "layout.export",
        Reply::Result(json!({
            "type": "layout_export",
            "layout": {
                "workspace_id": "w1",
                "tab_id": "w1:t1",
                "zoomed": false,
                "focused_pane_id": "w1:p1",
                "root": {
                    "type": "split",
                    "direction": "diagonal",
                    "ratio": 0.5,
                    "first": { "type": "pane", "pane_id": "w1:p1", "shell": "zsh" },
                    "second": { "type": "stack", "children": [{ "type": "pane", "pane_id": "w1:p2" }] },
                },
            },
        })),
    );
    let layout = client
        .layout_export(&LayoutExportParams::default())
        .await
        .unwrap();
    let LayoutNode::Split {
        direction,
        first,
        second,
        ..
    } = &layout.root
    else {
        panic!("expected a split, got {:?}", layout.root);
    };
    assert_eq!(*direction, SplitDirection::Other("diagonal".into()));
    assert!(matches!(&**first, LayoutNode::Pane(pane) if pane.pane_id.as_deref() == Some("w1:p1")));
    let LayoutNode::Other(raw) = &**second else {
        panic!("expected an untyped node, got {second:?}");
    };
    assert_eq!(raw["type"], "stack");
    // Only the typed leaf is listed; the unknown node is kept as it came.
    assert_eq!(layout.root.pane_ids(), ["w1:p1"]);
    assert_eq!(
        serde_json::to_value(&layout).unwrap()["root"]["second"]["type"],
        "stack"
    );
}

#[tokio::test]
async fn a_changed_result_type_is_a_clear_error_not_a_panic() {
    let (fake, client) = start().await;
    fake.script(
        "tab.move",
        Reply::Result(json!({ "type": "tab_moved", "tab": {} })),
    );
    let error = client.tab_move("w1:t1", 0).await.unwrap_err();
    match &error {
        Error::UnexpectedResult {
            method,
            expected,
            got,
        } => {
            assert_eq!(method, "tab.move");
            assert_eq!(*expected, "tab_list");
            assert_eq!(got, "tab_moved");
        }
        other => panic!("expected UnexpectedResult, got {other:?}"),
    }
    assert!(!error.is_unsupported_method());

    // A result without a type tag.
    fake.script("agent.list", Reply::Result(json!({ "agents": [] })));
    assert!(matches!(
        client.agent_list().await,
        Err(Error::UnexpectedResult { got, .. }) if got.is_empty()
    ));
}

#[tokio::test]
async fn a_missing_identity_fails_a_single_row_call() {
    // A call that returns ONE row has nothing else to return: no identity,
    // no value.
    let (fake, client) = start().await;
    let mut agent = bare_agent();
    agent.as_object_mut().unwrap().remove("pane_id");
    fake.script(
        "agent.get",
        Reply::Result(json!({ "type": "agent_info", "agent": agent })),
    );
    let error = client.agent_get("worker").await.unwrap_err();
    match error {
        Error::Decode { method, source } => {
            assert_eq!(method, "agent.get");
            assert!(source.to_string().contains("pane_id"), "{source}");
        }
        other => panic!("expected Decode, got {other:?}"),
    }
}

#[tokio::test]
async fn one_undecodable_row_does_not_hide_the_other_rows() {
    let (fake, client) = start().await;
    let good = bare_agent();
    let mut no_identity = bare_agent();
    no_identity.as_object_mut().unwrap().remove("pane_id");
    let mut wrong_type = bare_agent();
    wrong_type["pane_id"] = json!("w1:p3");
    wrong_type["focused"] = json!("yes");

    // agent.list: two of four rows are odd; the two good ones come through.
    let mut other = bare_agent();
    other["pane_id"] = json!("w1:p2");
    fake.script(
        "agent.list",
        Reply::Result(json!({
            "type": "agent_list",
            "agents": [good, no_identity, other, wrong_type, "not even an object"],
        })),
    );
    let agents = client.agent_list().await.unwrap();
    assert_eq!(
        agents
            .iter()
            .map(|agent| agent.pane_id.as_str())
            .collect::<Vec<_>>(),
        ["w1:p1", "w1:p2"]
    );
    assert!(!agents.is_complete());
    assert_eq!(agents.skipped.len(), 3);
    assert_eq!(
        agents
            .skipped
            .iter()
            .map(|row| row.index)
            .collect::<Vec<_>>(),
        [1, 3, 4]
    );
    assert!(
        agents.skipped[0].error.contains("pane_id"),
        "{}",
        agents.skipped[0].error
    );
    // The row is kept as herdr sent it, so a caller can still say which
    // pane it was.
    assert_eq!(agents.skipped[1].raw["pane_id"], "w1:p3");

    // The same for the other list calls.
    let tab = |id: &str| json!({ "tab_id": id, "workspace_id": "w1" });
    fake.script(
        "tab.list",
        Reply::Result(
            json!({ "type": "tab_list", "tabs": [tab("w1:t1"), { "workspace_id": "w1" }, tab("w1:t3")] }),
        ),
    );
    let tabs = client.tab_list(None).await.unwrap();
    assert_eq!((tabs.len(), tabs.skipped.len()), (2, 1));
    assert_eq!(tabs[1].tab_id, "w1:t3");

    let pane = |id: &str| json!({ "pane_id": id, "terminal_id": "t", "workspace_id": "w1", "tab_id": "w1:t1" });
    fake.script(
        "pane.list",
        Reply::Result(
            json!({ "type": "pane_list", "panes": [{ "pane_id": 7 }, pane("w1:p1"), pane("w1:p2")] }),
        ),
    );
    let panes = client.pane_list(None).await.unwrap();
    assert_eq!((panes.len(), panes.skipped.len()), (2, 1));

    fake.script(
        "workspace.list",
        Reply::Result(
            json!({ "type": "workspace_list", "workspaces": [{ "label": "no id" }, { "workspace_id": "w1" }] }),
        ),
    );
    let workspaces = client.workspace_list().await.unwrap();
    assert_eq!((workspaces.len(), workspaces.skipped.len()), (1, 1));
    assert_eq!(workspaces[0].workspace_id, "w1");

    // A list where every row decodes is complete, and encodes as it came.
    fake.script(
        "tab.list",
        Reply::Result(json!({ "type": "tab_list", "tabs": [tab("w1:t1")] })),
    );
    let tabs = client.tab_list(None).await.unwrap();
    assert!(tabs.is_complete());
    assert_eq!(serde_json::to_value(&tabs).unwrap()[0]["tab_id"], "w1:t1");
}

/// A snapshot of three panes; `odd` is merged into the second one.
fn snapshot_with_odd_pane(odd: Value) -> Value {
    let pane = |n: u32| {
        json!({
            "pane_id": format!("w1:p{n}"),
            "terminal_id": format!("term_{n}"),
            "workspace_id": "w1",
            "tab_id": "w1:t1",
            "agent": "claude",
            "agent_status": "working",
        })
    };
    let mut second = pane(2);
    for (key, value) in odd.as_object().unwrap() {
        second[key] = value.clone();
    }
    json!({
        "type": "session_snapshot",
        "snapshot": {
            "version": "1.0.0",
            "workspaces": [{ "workspace_id": "w1" }],
            "tabs": [{ "tab_id": "w1:t1", "workspace_id": "w1" }],
            "panes": [pane(1), second.clone(), pane(3)],
            "agents": [pane(1), second, pane(3)],
            "layouts": [{
                "tab_id": "w1:t1",
                "panes": [{ "pane_id": "w1:p1" }, { "pane_id": "w1:p2" }, { "pane_id": "w1:p3" }],
                "splits": [{ "id": "s1", "direction": "right", "ratio": 0.5 }],
            }],
        },
    })
}

#[tokio::test]
async fn an_odd_nested_object_in_one_pane_keeps_every_pane() {
    // What a newer herdr might send inside ONE pane. None of it may cost the
    // status of the other panes, or of that pane itself.
    let (fake, client) = start().await;
    for (what, odd) in [
        (
            "agent_session without value",
            json!({ "agent_session": { "source": "s", "agent": "claude", "kind": "id" } }),
        ),
        (
            "agent_session.kind null",
            json!({ "agent_session": { "kind": null, "value": "abc" } }),
        ),
        (
            "agent_session not an object",
            json!({ "agent_session": "abc" }),
        ),
        (
            "a token that is not a string",
            json!({ "tokens": { "model": "m", "turns": 3, "fast": true, "cost": { "usd": 1 } } }),
        ),
        ("tokens not an object", json!({ "tokens": ["a", "b"] })),
        (
            "a state label that is not a string",
            json!({ "state_labels": { "phase": 2 } }),
        ),
        ("scroll of another shape", json!({ "scroll": "bottom" })),
        (
            "scroll with a field of the wrong type",
            json!({ "scroll": { "offset_from_bottom": "far" } }),
        ),
    ] {
        fake.script(
            "session.snapshot",
            Reply::Result(snapshot_with_odd_pane(odd)),
        );
        let snapshot = client
            .session_snapshot()
            .await
            .unwrap_or_else(|error| panic!("{what}: {error}"));
        assert_eq!(snapshot.panes.len(), 3, "{what}");
        assert_eq!(snapshot.agents.len(), 3, "{what}");
        assert_eq!(snapshot.skipped_rows(), 0, "{what}");
        for agent in &snapshot.agents {
            assert_eq!(agent.agent_status, AgentStatus::Working, "{what}");
        }
        let odd_pane = &snapshot.panes[1];
        assert_eq!(odd_pane.pane_id, "w1:p2", "{what}");
        match what {
            "agent_session without value" | "agent_session not an object" => {
                assert_eq!(odd_pane.agent_session, None, "{what}")
            }
            "agent_session.kind null" => {
                let session = odd_pane.agent_session.as_ref().expect(what);
                assert_eq!(session.value, "abc");
                assert_eq!(session.kind, AgentSessionRefKind::Other(String::new()));
            }
            "a token that is not a string" => {
                let tokens: Vec<(&str, &str)> = odd_pane
                    .tokens
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect();
                assert_eq!(tokens, [("fast", "true"), ("model", "m"), ("turns", "3")]);
            }
            "tokens not an object" => assert!(odd_pane.tokens.is_empty()),
            "a state label that is not a string" => {
                assert_eq!(odd_pane.state_labels["phase"], "2")
            }
            _ => assert_eq!(odd_pane.scroll, None, "{what}"),
        }
    }

    // A workspace whose worktree object changed shape keeps its row.
    fake.script(
        "workspace.list",
        Reply::Result(json!({
            "type": "workspace_list",
            "workspaces": [{ "workspace_id": "w1", "worktree": { "repo_key": 5 } }, { "workspace_id": "w2" }],
        })),
    );
    let workspaces = client.workspace_list().await.unwrap();
    assert_eq!(workspaces.len(), 2);
    assert!(workspaces.is_complete());
    assert_eq!(workspaces[0].worktree, None);

    // `ping` capabilities of another shape.
    fake.script(
        "ping",
        Reply::Result(
            json!({ "type": "pong", "version": "3.0.0", "capabilities": ["live_handoff"] }),
        ),
    );
    let pong = client.ping().await.unwrap();
    assert_eq!(pong.version, "3.0.0");
    assert_eq!(pong.capabilities, None);
}

#[tokio::test]
async fn an_undecodable_row_in_the_snapshot_is_counted_not_fatal() {
    let (fake, client) = start().await;
    let mut result = snapshot_with_odd_pane(json!({ "focused": "yes" }));
    // A layout whose pane entry has no id, next to a good one.
    result["snapshot"]["layouts"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "tab_id": "w1:t2", "panes": [{ "focused": true }] }));
    // A split without direction and ratio.
    result["snapshot"]["layouts"][0]["splits"] = json!([{ "id": "s1" }]);
    fake.script("session.snapshot", Reply::Result(result));

    let snapshot = client.session_snapshot().await.unwrap();
    // The odd pane is left out of both lists; the other panes are there.
    assert_eq!(
        snapshot
            .panes
            .iter()
            .map(|pane| pane.pane_id.as_str())
            .collect::<Vec<_>>(),
        ["w1:p1", "w1:p3"]
    );
    assert_eq!(snapshot.agents.len(), 2);
    assert_eq!(snapshot.panes.skipped.len(), 1);
    assert_eq!(snapshot.panes.skipped[0].index, 1);
    assert_eq!(snapshot.panes.skipped[0].raw["pane_id"], "w1:p2");
    assert_eq!(snapshot.agents.skipped.len(), 1);
    assert_eq!(snapshot.layouts.skipped.len(), 1);
    assert_eq!(snapshot.skipped_rows(), 3);
    assert!(snapshot.tabs.is_complete() && snapshot.workspaces.is_complete());

    // The split without direction and ratio decodes with values herdr never
    // sends, so they read as "not sent".
    let split = &snapshot.layouts[0].splits[0];
    assert_eq!(split.id, "s1");
    assert_eq!(split.direction, SplitDirection::Other(String::new()));
    assert_eq!(split.ratio, 0.0);
}

#[tokio::test]
async fn results_of_calls_that_changed_something_decode_without_their_details() {
    // After a swap, move or resize the change has happened. A result whose
    // nested layout or pane does not fit must not turn that into an error.
    let (fake, client) = start().await;
    fake.script(
        "pane.swap",
        Reply::Result(
            json!({ "type": "pane_swap", "swap": { "changed": true, "source_pane_id": "a" } }),
        ),
    );
    let swap = client
        .pane_swap(&PaneSwapParams::explicit("a", "b"))
        .await
        .unwrap();
    assert!(swap.changed);
    assert_eq!(swap.layout, PaneLayoutSnapshot::default());

    fake.script(
        "pane.resize",
        Reply::Result(json!({
            "type": "pane_resize",
            "resize": { "changed": true, "layout": { "panes": "none" } },
        })),
    );
    let resize = client
        .pane_resize(&PaneResizeParams {
            pane_id: None,
            direction: PaneDirection::Right,
            amount: None,
        })
        .await
        .unwrap();
    assert!(resize.changed);
    assert_eq!(resize.layout.tab_id, "");

    fake.script(
        "pane.move",
        Reply::Result(json!({
            "type": "pane_move",
            "move_result": {
                "changed": true,
                "previous_pane_id": "w1:p1",
                "pane": { "pane_id": "w2:p1" },
                "created_tab": { "label": "no id" },
                "created_workspace": 5,
                "source_layout": { "panes": 1 },
            },
        })),
    );
    let moved = client
        .pane_move(&PaneMoveParams {
            pane_id: "w1:p1".into(),
            destination: PaneMoveDestination::NewWorkspace {
                label: None,
                tab_label: None,
            },
            focus: false,
        })
        .await
        .unwrap();
    assert!(moved.changed);
    assert_eq!(moved.previous_pane_id, "w1:p1");
    // The pane had no terminal id and could not be typed: it reads as empty.
    assert_eq!(*moved.pane, PaneInfo::default());
    assert_eq!(*moved.target_layout, PaneLayoutSnapshot::default());
    assert_eq!(moved.created_tab, None);
    assert_eq!(moved.created_workspace, None);
    assert_eq!(moved.source_layout, None);

    // A layout tree: a split without ratio is kept untyped, the rest of the
    // tree is typed; a result without a tree still decodes.
    fake.script(
        "layout.set_split_ratio",
        Reply::Result(json!({
            "type": "layout_split_ratio_set",
            "layout": {
                "tab_id": "w1:t1",
                "root": {
                    "type": "split",
                    "direction": "right",
                    "ratio": 0.5,
                    "first": { "type": "pane", "pane_id": "w1:p1" },
                    "second": {
                        "type": "split",
                        "direction": "down",
                        "first": { "type": "pane", "pane_id": "w1:p2" },
                        "second": { "type": "pane", "pane_id": "w1:p3" },
                    },
                },
            },
        })),
    );
    let params = LayoutSetSplitRatioParams {
        tab_id: None,
        pane_id: None,
        path: vec![],
        ratio: 0.5,
    };
    let layout = client.layout_set_split_ratio(&params).await.unwrap();
    assert_eq!(layout.root.splits().len(), 1);
    assert_eq!(layout.root.pane_ids(), ["w1:p1"]);
    let LayoutNode::Split { second, .. } = &layout.root else {
        panic!("expected a split, got {:?}", layout.root);
    };
    assert!(matches!(&**second, LayoutNode::Other(raw) if raw["direction"] == "down"));

    fake.script(
        "layout.set_split_ratio",
        Reply::Result(json!({ "type": "layout_split_ratio_set", "layout": { "tab_id": "w1:t1" } })),
    );
    let layout = client.layout_set_split_ratio(&params).await.unwrap();
    assert_eq!(layout.root, LayoutNode::Other(Value::Null));
    assert!(layout.root.pane_ids().is_empty());
}

#[tokio::test]
async fn what_is_still_required() {
    // The fields without which a value means nothing stay required.
    let (fake, client) = start().await;

    // `pane.read` without text is an error, not an empty screen.
    fake.script(
        "pane.read",
        Reply::Result(
            json!({ "type": "pane_read", "read": { "pane_id": "w1:p1", "source": "visible" } }),
        ),
    );
    let error = client
        .pane_read(&PaneReadParams::visible("w1:p1"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Decode { source, .. } if source.to_string().contains("text")),
        "{error:?}"
    );
    // The source is only an echo of the request and may be missing.
    fake.script(
        "pane.read",
        Reply::Result(json!({ "type": "pane_read", "read": { "pane_id": "w1:p1", "text": "$ " } })),
    );
    let read = client
        .pane_read(&PaneReadParams::visible("w1:p1"))
        .await
        .unwrap();
    assert_eq!(read.text, "$ ");
    assert_eq!(read.source, ReadSource::Other(String::new()));

    // The row or list a result is about.
    fake.script("agent.list", Reply::Result(json!({ "type": "agent_list" })));
    assert!(matches!(
        client.agent_list().await,
        Err(Error::Decode { .. })
    ));
    fake.script(
        "agent.list",
        Reply::Result(json!({ "type": "agent_list", "agents": { "w1:p1": {} } })),
    );
    assert!(matches!(
        client.agent_list().await,
        Err(Error::Decode { .. })
    ));
    fake.script("pane.get", Reply::Result(json!({ "type": "pane_info" })));
    assert!(matches!(
        client.pane_get("w1:p1").await,
        Err(Error::Decode { .. })
    ));
}

#[tokio::test]
async fn unknown_error_codes_are_kept() {
    let (fake, client) = start().await;
    fake.script(
        "agent.list",
        Reply::error("quota_exceeded", "too many agents"),
    );
    let error = client.agent_list().await.unwrap_err();
    assert_eq!(
        error.code(),
        Some(&ErrorCode::Other("quota_exceeded".into()))
    );
    let Error::Api(api) = error else {
        panic!("expected an api error");
    };
    assert_eq!(api.method, "agent.list");
    assert_eq!(api.message, "too many agents");
    assert_eq!(
        api.to_string(),
        "agent.list: too many agents (quota_exceeded)"
    );

    // An error body without code or message still decodes.
    fake.script(
        "agent.list",
        Reply::RawLine(r#"{"id":"x","error":{}}"#.into()),
    );
    let error = client.agent_list().await.unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::Other(String::new())));
}

#[test]
fn unknown_events_and_broken_payloads_become_other() {
    // A kind this client does not know.
    let envelope = json!({ "event": "pane_teleported", "data": { "type": "pane_teleported", "pane_id": "w1:p1" } });
    let event = Event::from_envelope(&envelope).unwrap();
    assert_eq!(
        event,
        Event::Other {
            event: "pane_teleported".into(),
            data: envelope["data"].clone(),
        }
    );
    assert!(!event.is_typed());
    assert_eq!(event.name(), "pane_teleported");
    assert_eq!(event.to_envelope(), envelope);

    // A known kind whose payload lost its identity.
    let envelope =
        json!({ "event": "pane_closed", "data": { "type": "pane_closed", "workspace_id": "w1" } });
    assert!(!Event::from_envelope(&envelope).unwrap().is_typed());

    // A known kind with extra fields and an unknown status still types.
    let envelope = json!({
        "event": "pane.agent_status_changed",
        "data": { "pane_id": "w1:p1", "workspace_id": "w1", "agent_status": "hibernating", "why": "idle timer" },
    });
    match Event::from_envelope(&envelope).unwrap() {
        Event::PaneAgentStatusChanged(change) => {
            assert_eq!(
                change.agent_status,
                AgentStatus::Other("hibernating".into())
            )
        }
        other => panic!("expected a status change, got {other:?}"),
    }

    // Lifecycle data without its type tag is typed by the envelope name.
    let envelope =
        json!({ "event": "tab_closed", "data": { "tab_id": "w1:t2", "workspace_id": "w1" } });
    assert!(matches!(
        Event::from_envelope(&envelope).unwrap(),
        Event::TabClosed { tab_id, .. } if tab_id == "w1:t2"
    ));

    // Not an event at all.
    assert_eq!(
        Event::from_envelope(&json!({ "id": "x", "result": {} })),
        None
    );
}

#[test]
fn unknown_subscription_entries_are_passed_through() {
    let raw = json!({ "type": "pane.teleported", "pane_id": "w1:p1", "radius": 3 });
    let subscription = Subscription::from_value(raw.clone());
    assert_eq!(subscription, Subscription::Custom(raw.clone()));
    assert_eq!(subscription.pane_id(), Some("w1:p1"));
    assert_eq!(serde_json::to_value(&subscription).unwrap(), raw);

    // Kinds that exist as events but not as subscriptions stay untyped.
    for kind in ["pane.output_changed", "pane.agent_status_changed"] {
        let raw = json!({ "type": kind });
        assert_eq!(
            Subscription::from_value(raw.clone()),
            Subscription::Custom(raw)
        );
    }
}

#[test]
fn request_enums_can_carry_values_a_newer_herdr_adds() {
    let params = PaneReadParams::new("w1:p1", ReadSource::Other("scrollback".into()));
    assert_eq!(
        serde_json::to_value(&params).unwrap()["source"],
        "scrollback"
    );
    assert_eq!(ReadSource::from_wire("recent"), ReadSource::Recent);
    assert_eq!(
        ReadSource::KNOWN,
        ["visible", "recent", "recent_unwrapped", "detection"]
    );
    assert_eq!(AgentStatus::Blocked.to_string(), "blocked");
}

//! The fake's additions for herdd, each seen
//! through the real `Client` the way herdd's observer and executor see them.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::{Duration, Instant};

use herdr_client::fake::{FakeHerdr, LaunchOutcome, LaunchPlan, PromptPlan, RESTORE_ERROR_MESSAGE};
use herdr_client::*;

async fn start() -> (FakeHerdr, Client) {
    let fake = FakeHerdr::start().await.expect("fake server");
    let client = fake.client();
    (fake, client)
}

/// Polls `probe` every 10 ms until it returns `Some`, for at most 5 s.
async fn wait_for<T, F, Fut>(what: &str, mut probe: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(value) = probe().await {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The next event of a stream, within 2 s.
async fn next_event(stream: &mut EventStream) -> Event {
    tokio::time::timeout(Duration::from_secs(2), stream.next_event())
        .await
        .expect("an event within 2 s")
        .expect("an event, not an error")
}

fn start_params(name: &str, pane_id: &str, args: &[&str]) -> AgentStartParams {
    AgentStartParams {
        name: name.into(),
        kind: "claude".into(),
        pane_id: pane_id.into(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        timeout_ms: Some(30_000),
    }
}

fn prompt(target: &str, text: &str) -> AgentPromptParams {
    AgentPromptParams {
        target: target.into(),
        text: text.into(),
        wait: None,
    }
}

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn status_entry(pane_id: &str) -> Subscription {
    Subscription::PaneAgentStatusChanged {
        pane_id: pane_id.into(),
        agent_status: None,
    }
}

fn status_of(event: &Event) -> AgentStatus {
    match event {
        Event::PaneAgentStatusChanged(change) => change.agent_status.clone(),
        other => panic!("expected a status event, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// pane.process_info
// ---------------------------------------------------------------------------

#[tokio::test]
async fn h1_process_info_shows_the_shell_before_and_the_argv_after_a_start() {
    let (_fake, client) = start().await;
    // Before `agent.start`: the foreground group is the shell.
    let before = client.pane_process_info("w1:p1").await.unwrap();
    assert!(before.foreground_is_shell(), "{before:?}");
    let shell = before.shell_pid.unwrap();

    client
        .agent_start(&start_params(
            "worker-1",
            "w1:p1",
            &["--permission-mode", "default"],
        ))
        .await
        .unwrap();

    // After: the agent leads the foreground group with the argv asked for.
    let after = client.pane_process_info("w1:p1").await.unwrap();
    assert!(!after.foreground_is_shell(), "{after:?}");
    assert_eq!(after.shell_pid, Some(shell), "the shell is still there");
    let leader = after.foreground_group_leader().expect("a group leader");
    assert_ne!(leader.pid, Some(shell));
    assert_eq!(
        leader.argv.as_deref(),
        Some(
            &[
                "claude".to_owned(),
                "--permission-mode".into(),
                "default".into()
            ][..]
        )
    );
    assert_eq!(leader.name, "claude");
}

// ---------------------------------------------------------------------------
// workspace.create
// ---------------------------------------------------------------------------

#[tokio::test]
async fn h2_workspace_create_gives_a_root_pane_to_start_the_first_session_in() {
    let (fake, client) = start().await;
    let mut events = client
        .events_subscribe(vec![Subscription::Lifecycle(
            LifecycleKind::WorkspaceCreated,
        )])
        .await
        .unwrap();

    let created = client
        .workspace_create(&WorkspaceCreateParams {
            cwd: Some("/home/user/src/example".into()),
            env: env(&[
                ("HERD_SESSION", "s-1"),
                ("HERD_HOME", "/home/user/.herd-test"),
            ]),
            focus: true,
            label: Some("ACME-123".into()),
            source_workspace_id: None,
        })
        .await
        .unwrap();
    let root = created.root_pane.pane_id.clone();

    // The fake emits `workspace_created` (and nothing for the root tab and
    // pane; whether herdr does is not checked).
    match next_event(&mut events).await {
        Event::WorkspaceCreated { workspace } => {
            assert_eq!(workspace.workspace_id, created.workspace.workspace_id)
        }
        other => panic!("expected workspace_created, got {other:?}"),
    }
    // `focus: true` moves the session's focus to it.
    let snapshot = client.session_snapshot().await.unwrap();
    assert_eq!(
        snapshot.focused_workspace_id.as_deref(),
        Some(created.workspace.workspace_id.as_str())
    );
    assert_eq!(snapshot.focused_pane_id.as_deref(), Some(root.as_str()));
    // The root pane runs a shell, has the env, and takes an agent.
    assert!(client
        .pane_process_info(&root)
        .await
        .unwrap()
        .foreground_is_shell());
    assert_eq!(
        fake.with_model(|model| model.pane_env(&root).cloned()),
        Some(env(&[
            ("HERD_SESSION", "s-1"),
            ("HERD_HOME", "/home/user/.herd-test")
        ]))
    );
    let started = client
        .agent_start(&start_params("worker-1", &root, &[]))
        .await
        .unwrap();
    assert_eq!(started.agent.workspace_id, created.workspace.workspace_id);

    // Without `cwd`, the source workspace's focused pane gives it.
    let followed = client
        .workspace_create(&WorkspaceCreateParams {
            source_workspace_id: Some(created.workspace.workspace_id.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        followed.root_pane.cwd.as_deref(),
        Some("/home/user/src/example")
    );
}

// ---------------------------------------------------------------------------
// Environment per pane
// ---------------------------------------------------------------------------

#[tokio::test]
async fn h3_the_env_given_at_creation_is_kept_per_pane_and_not_inherited() {
    let (fake, client) = start().await;
    let tab = client
        .tab_create(&TabCreateParams {
            env: env(&[("HERD_SESSION", "tab")]),
            ..Default::default()
        })
        .await
        .unwrap();
    let split = client
        .pane_split(&PaneSplitParams {
            env: env(&[("HERD_SESSION", "split")]),
            ..PaneSplitParams::new(&tab.root_pane.pane_id, SplitDirection::Right)
        })
        .await
        .unwrap();
    let workspace = client
        .workspace_create(&WorkspaceCreateParams {
            env: env(&[("HERD_SESSION", "workspace")]),
            ..Default::default()
        })
        .await
        .unwrap();
    // A split of the workspace's root without env gets none: herdr does not
    // pass a pane's env on.
    let bare = client
        .pane_split(&PaneSplitParams::new(
            &workspace.root_pane.pane_id,
            SplitDirection::Down,
        ))
        .await
        .unwrap();

    let env_of = |pane: &str| fake.with_model(|model| model.pane_env(pane).cloned());
    assert_eq!(
        env_of(&tab.root_pane.pane_id),
        Some(env(&[("HERD_SESSION", "tab")]))
    );
    assert_eq!(
        env_of(&split.pane_id),
        Some(env(&[("HERD_SESSION", "split")]))
    );
    assert_eq!(
        env_of(&workspace.root_pane.pane_id),
        Some(env(&[("HERD_SESSION", "workspace")]))
    );
    assert_eq!(env_of(&bare.pane_id), Some(BTreeMap::new()));
    assert_eq!(env_of("w1:p1"), Some(BTreeMap::new()), "a seeded pane");
    assert_eq!(env_of("w9:p9"), None);
}

// ---------------------------------------------------------------------------
// The process model
// ---------------------------------------------------------------------------

#[tokio::test]
async fn h4_a_test_can_garble_the_argv_or_put_the_shell_back() {
    let (fake, client) = start().await;
    client
        .agent_start(&start_params("worker-1", "w1:p1", &["--model", "opus"]))
        .await
        .unwrap();

    // A garbled launch line: herdd's argv compare sees it.
    assert!(fake.with_model(|model| model.set_process_argv(
        "w1:p1",
        vec!["claude".into(), "--model".into(), "sonnet".into()]
    )));
    let info = client.pane_process_info("w1:p1").await.unwrap();
    assert_eq!(
        info.foreground_group_leader().unwrap().argv.as_deref(),
        Some(&["claude".to_owned(), "--model".into(), "sonnet".into()][..])
    );
    assert!(!info.foreground_is_shell());

    // The shell back in front: the row stays, but herdr refuses to type.
    assert!(fake.with_model(|model| model.set_foreground_shell("w1:p1")));
    assert!(client
        .pane_process_info("w1:p1")
        .await
        .unwrap()
        .foreground_is_shell());
    assert_eq!(client.agent_list().await.unwrap().len(), 1);
    let refused = client
        .agent_prompt(&prompt("worker-1", "hello"))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some(&ErrorCode::AgentNotReady));
    assert!(refused
        .to_string()
        .contains("no longer the pane foreground process"));

    // A process put in front of a plain shell.
    assert!(fake.with_model(|model| model.set_process_argv("w1:p1", vec!["cat".into()])));
    let info = client.pane_process_info("w1:p1").await.unwrap();
    assert!(!info.foreground_is_shell());
    assert_eq!(info.foreground_group_leader().unwrap().name, "cat");
    assert!(!fake.with_model(|model| model.set_process_argv("w9:p9", vec![])));
}

// ---------------------------------------------------------------------------
// Launch plans
// ---------------------------------------------------------------------------

#[tokio::test]
async fn h5_by_default_a_started_agent_is_idle_and_ready_at_once() {
    let (_fake, client) = start().await;
    let started = client
        .agent_start(&start_params("worker-1", "w1:p1", &[]))
        .await
        .unwrap();
    // The answer is herdr's: still pending.
    assert!(started.agent.launch_pending);
    let agent = client.agent_get("worker-1").await.unwrap();
    assert!(!agent.launch_pending);
    assert!(agent.interactive_ready);
    assert_eq!(agent.agent_status, AgentStatus::Idle);
}

#[tokio::test]
async fn h5_ready_after_a_delay_sets_status_screen_and_session() {
    let (fake, client) = start().await;
    let session = AgentSessionInfo {
        source: "herd".into(),
        agent: "claude".into(),
        kind: AgentSessionRefKind::Id,
        value: "0b6f3a52-0000-4000-8000-000000000001".into(),
    };
    fake.on_agent_start(LaunchPlan {
        delay: Duration::from_millis(300),
        outcome: LaunchOutcome::Ready {
            status: AgentStatus::Done,
            screen: Some("> \n".into()),
            session: Some(session.clone()),
        },
    });
    let mut status = client
        .events_subscribe(vec![status_entry("w1:p1")])
        .await
        .unwrap();
    let asked = Instant::now();
    let started = client
        .agent_start(&start_params("worker-1", "w1:p1", &[]))
        .await
        .unwrap();
    assert!(
        asked.elapsed() < Duration::from_millis(300),
        "answered at once"
    );
    assert!(started.agent.launch_pending);
    assert!(client.agent_get("worker-1").await.unwrap().launch_pending);

    let ready = wait_for("the agent to become ready", || async {
        Some(client.agent_get("worker-1").await.unwrap()).filter(|agent| !agent.launch_pending)
    })
    .await;
    assert!(asked.elapsed() >= Duration::from_millis(300));
    assert_eq!(ready.agent_status, AgentStatus::Done);
    assert!(ready.interactive_ready);
    assert_eq!(ready.agent_session, Some(session));
    let screen = client
        .pane_read(&PaneReadParams::visible("w1:p1"))
        .await
        .unwrap();
    assert_eq!(screen.text, "> \n");
    // The status change went out like `set_agent_status`.
    assert_eq!(status_of(&next_event(&mut status).await), AgentStatus::Done);
}

#[tokio::test]
async fn h5_a_start_dialog_answers_agent_not_ready_and_leaves_a_blocked_pending_row() {
    let (fake, client) = start().await;
    let dialog =
        "Do you trust the files in this folder?\n> 1. Yes, I trust this folder\n  2. No, exit\n";
    fake.on_agent_start(LaunchPlan {
        delay: Duration::from_millis(200),
        outcome: LaunchOutcome::BlockedAtDialog {
            screen: dialog.into(),
        },
    });
    let asked = Instant::now();
    let error = client
        .agent_start(&start_params("worker-1", "w1:p1", &[]))
        .await
        .unwrap_err();
    assert!(
        asked.elapsed() >= Duration::from_millis(200),
        "answered after the delay"
    );
    assert_eq!(error.code(), Some(&ErrorCode::AgentNotReady));
    assert!(!error.is_outcome_unknown());
    assert!(
        error.to_string().contains("blocked during startup"),
        "{error}"
    );

    let agents = client.agent_list().await.unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].name.as_deref(), Some("worker-1"));
    assert_eq!(agents[0].agent_status, AgentStatus::Blocked);
    assert!(agents[0].launch_pending);
    let screen = client
        .pane_read(&PaneReadParams::visible("w1:p1"))
        .await
        .unwrap();
    assert_eq!(screen.text, dialog);
    // herdr types nothing into a blocked agent.
    let refused = client
        .agent_prompt(&prompt("worker-1", "hello"))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some(&ErrorCode::AgentBlocked));

    // The plan stays in force for the next start.
    let tab = client
        .tab_create(&TabCreateParams::default())
        .await
        .unwrap();
    let again = client
        .agent_start(&start_params("worker-2", &tab.root_pane.pane_id, &[]))
        .await
        .unwrap_err();
    assert_eq!(again.code(), Some(&ErrorCode::AgentNotReady));
}

#[tokio::test]
async fn h5_a_start_timeout_leaves_the_agent_running_without_its_name() {
    let (fake, client) = start().await;
    fake.on_agent_start(LaunchPlan {
        delay: Duration::from_millis(100),
        outcome: LaunchOutcome::Timeout,
    });
    let error = client
        .agent_start(&start_params("worker-1", "w1:p1", &[]))
        .await
        .unwrap_err();
    // herdr's `timeout` error, not the client's own timeout.
    assert_eq!(error.code(), Some(&ErrorCode::Timeout));
    assert!(matches!(error, Error::Api(_)), "{error:?}");

    let agents = client.agent_list().await.unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].pane_id, "w1:p1");
    assert_eq!(agents[0].name, None);
    assert_eq!(agents[0].agent_status, AgentStatus::Working);
    assert!(!agents[0].interactive_ready);
    assert!(client
        .agent_get("worker-1")
        .await
        .unwrap_err()
        .is_not_found());
    assert!(!client
        .pane_process_info("w1:p1")
        .await
        .unwrap()
        .foreground_is_shell());
}

#[tokio::test]
async fn h5_a_hanging_start_is_an_unknown_outcome_for_the_client() {
    let fake = FakeHerdr::start().await.unwrap();
    let client = Client::with_config(
        fake.socket_path(),
        ClientConfig {
            request_timeout: Duration::from_millis(300),
            ..ClientConfig::default()
        },
    );
    fake.on_agent_start(LaunchPlan {
        delay: Duration::ZERO,
        outcome: LaunchOutcome::Hang,
    });
    let error = client
        .agent_start(&start_params("worker-1", "w1:p1", &[]))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Timeout { .. }), "{error:?}");
    assert!(error.is_outcome_unknown());
    // The start did happen: the row is there, still pending.
    let agent = client.agent_get("worker-1").await.unwrap();
    assert!(agent.launch_pending);
}

#[tokio::test]
async fn h5_a_harness_that_exits_at_once_leaves_no_row_and_the_shell_in_front() {
    let (fake, client) = start().await;
    fake.on_agent_start(LaunchPlan {
        delay: Duration::from_millis(50),
        outcome: LaunchOutcome::ExitAtOnce,
    });
    let error = client
        .agent_start(&start_params("worker-1", "w1:p1", &["--bogus"]))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::Timeout));
    assert!(client.agent_list().await.unwrap().is_empty());
    assert!(client
        .pane_process_info("w1:p1")
        .await
        .unwrap()
        .foreground_is_shell());
}

// ---------------------------------------------------------------------------
// Prompt plans
// ---------------------------------------------------------------------------

#[tokio::test]
async fn h6_by_default_a_prompt_makes_the_agent_work_and_stay_working() {
    let (fake, client) = start().await;
    fake.with_model(|model| {
        model.add_agent("w1:p1", Some("worker-1"), "claude", AgentStatus::Idle)
    });
    client
        .agent_prompt(&prompt("worker-1", "herd next"))
        .await
        .unwrap();
    assert_eq!(
        client.agent_get("worker-1").await.unwrap().agent_status,
        AgentStatus::Working
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        client.agent_get("worker-1").await.unwrap().agent_status,
        AgentStatus::Working
    );
}

#[tokio::test]
async fn h6_a_turn_goes_working_then_rests_with_a_new_screen() {
    let (fake, client) = start().await;
    fake.with_model(|model| {
        model.add_agent("w1:p1", Some("worker-1"), "claude", AgentStatus::Idle)
    });
    fake.on_agent_prompt(PromptPlan::Turn {
        working_after: Duration::from_millis(150),
        working_for: Duration::from_millis(150),
        then: AgentStatus::Done,
        screen_after: Some("done.\n> \n".into()),
    });
    let mut status = client
        .events_subscribe(vec![status_entry("w1:p1")])
        .await
        .unwrap();
    client
        .agent_prompt(&prompt("worker-1", "herd next"))
        .await
        .unwrap();
    // The turn has not started yet.
    assert_eq!(
        client.agent_get("worker-1").await.unwrap().agent_status,
        AgentStatus::Idle
    );
    assert_eq!(
        status_of(&next_event(&mut status).await),
        AgentStatus::Working
    );
    assert_eq!(status_of(&next_event(&mut status).await), AgentStatus::Done);
    assert_eq!(
        client.agent_get("worker-1").await.unwrap().agent_status,
        AgentStatus::Done
    );
    let screen = client
        .pane_read(&PaneReadParams::visible("w1:p1"))
        .await
        .unwrap();
    assert_eq!(screen.text, "done.\n> \n");
}

#[tokio::test]
async fn h6_no_turn_leaves_the_text_on_the_screen_and_the_status_as_it_was() {
    let (fake, client) = start().await;
    fake.with_model(|model| model.add_agent("w1:p1", Some("worker-1"), "codex", AgentStatus::Idle));
    fake.on_agent_prompt(PromptPlan::NoTurn);
    client
        .agent_prompt(&prompt("worker-1", "herd next"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        client.agent_get("worker-1").await.unwrap().agent_status,
        AgentStatus::Idle
    );
    let screen = client
        .pane_read(&PaneReadParams::visible("w1:p1"))
        .await
        .unwrap();
    assert!(screen.text.contains("herd next"), "{:?}", screen.text);
}

#[tokio::test]
async fn h6_a_dropped_connection_is_an_unknown_outcome_with_the_text_typed() {
    let (fake, client) = start().await;
    fake.with_model(|model| {
        model.add_agent("w1:p1", Some("worker-1"), "claude", AgentStatus::Idle)
    });
    fake.on_agent_prompt(PromptPlan::DropConnection);
    let error = client
        .agent_prompt(&prompt("worker-1", "herd next"))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::ConnectionClosed { .. }), "{error:?}");
    assert!(error.is_outcome_unknown());
    assert!(fake
        .with_model(|model| model.screen("w1:p1").unwrap().to_owned())
        .contains("herd next"));
    // herdr's refusals still come first: nothing typed, a clean error.
    fake.set_agent_status("w1:p1", AgentStatus::Blocked);
    let refused = client
        .agent_prompt(&prompt("worker-1", "again"))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some(&ErrorCode::AgentBlocked));
}

// ---------------------------------------------------------------------------
// Restart like herdr
// ---------------------------------------------------------------------------

#[tokio::test]
async fn h7_a_restart_keeps_the_layout_and_loses_terminals_agents_and_env() {
    let (mut fake, client) = start().await;
    let tab = client
        .tab_create(&TabCreateParams {
            label: Some("work".into()),
            cwd: Some("/home/user/src/example".into()),
            env: env(&[("HERD_SESSION", "s-1")]),
            ..Default::default()
        })
        .await
        .unwrap();
    let pane = tab.root_pane.pane_id.clone();
    client.pane_rename(&pane, Some("worker")).await.unwrap();
    client
        .agent_start(&start_params("worker-1", &pane, &[]))
        .await
        .unwrap();
    client
        .pane_report_agent_session(&PaneReportAgentSessionParams {
            pane_id: pane.clone(),
            source: "herd".into(),
            agent: "claude".into(),
            agent_session_id: Some("session-1".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    client
        .pane_report_metadata(&PaneReportMetadataParams {
            pane_id: pane.clone(),
            source: "herd".into(),
            title: Some("busy".into()),
            tokens: [("herd".to_owned(), Some("s-1".to_owned()))].into(),
            ..Default::default()
        })
        .await
        .unwrap();
    client.pane_send_keys(&pane, &["enter"]).await.unwrap();
    let before = client.session_snapshot().await.unwrap();
    let shell_before = client.pane_process_info(&pane).await.unwrap().shell_pid;
    // A launch plan still waiting when herdr restarts does nothing after.
    fake.on_agent_start(LaunchPlan {
        delay: Duration::from_millis(200),
        ..Default::default()
    });
    client
        .agent_start(&start_params("worker-2", "w1:p1", &[]))
        .await
        .unwrap();
    let mut events = client
        .events_subscribe(vec![Subscription::Lifecycle(LifecycleKind::TabCreated)])
        .await
        .unwrap();

    fake.restart_like_herdr().await.unwrap();

    // Subscriptions are gone with the old server.
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), events.next_event())
            .await
            .unwrap(),
        Err(Error::ConnectionClosed { .. })
    ));
    // The same socket path answers again.
    let after = client.session_snapshot().await.unwrap();
    let ids =
        |snapshot: &SessionSnapshot| -> Vec<(String, String, Option<String>, Option<String>)> {
            snapshot
                .panes
                .iter()
                .map(|pane| {
                    (
                        pane.pane_id.clone(),
                        pane.tab_id.clone(),
                        pane.label.clone(),
                        pane.cwd.clone(),
                    )
                })
                .collect()
        };
    assert_eq!(
        ids(&after),
        ids(&before),
        "pane ids, tabs, labels and cwd are kept"
    );
    let tabs = |snapshot: &SessionSnapshot| -> Vec<(String, String)> {
        snapshot
            .tabs
            .iter()
            .map(|tab| (tab.tab_id.clone(), tab.label.clone()))
            .collect()
    };
    assert_eq!(tabs(&after), tabs(&before));
    assert_eq!(
        after.tabs[1].agent_status,
        AgentStatus::Unknown,
        "no agent any more"
    );
    assert_eq!(after.focused_pane_id, before.focused_pane_id);
    for (old, new) in before.panes.iter().zip(after.panes.iter()) {
        assert_ne!(old.terminal_id, new.terminal_id, "{}", old.pane_id);
        assert_eq!(new.title, None);
        assert!(new.tokens.is_empty());
        assert_eq!(new.agent_session, None);
        assert_eq!(new.agent, None);
    }
    assert!(after.agents.is_empty());
    assert!(client.agent_list().await.unwrap().is_empty());
    assert_eq!(
        fake.with_model(|model| model.pane_env(&pane).cloned()),
        Some(BTreeMap::new())
    );
    assert_eq!(
        fake.with_model(|model| model.screen(&pane).map(str::to_owned)),
        Some(String::new())
    );
    assert_eq!(
        fake.with_model(|model| model.keys(&pane).map(<[String]>::len)),
        Some(0)
    );
    let info = client.pane_process_info(&pane).await.unwrap();
    assert!(info.foreground_is_shell());
    assert_ne!(info.shell_pid, shell_before, "a new shell");

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        client.agent_list().await.unwrap().is_empty(),
        "the old launch plan did not bring an agent back"
    );
}

// ---------------------------------------------------------------------------
// An agent exits, a pane loses its directory
// ---------------------------------------------------------------------------

#[tokio::test]
async fn h8_an_exiting_agent_leaves_the_list_and_gives_the_shell_back() {
    let (fake, client) = start().await;
    client
        .agent_start(&start_params("worker-1", "w1:p1", &[]))
        .await
        .unwrap();
    assert_eq!(client.agent_list().await.unwrap().len(), 1);

    assert!(fake.with_model(|model| model.exit_agent("w1:p1")));
    assert!(client.agent_list().await.unwrap().is_empty());
    assert!(client
        .agent_get("worker-1")
        .await
        .unwrap_err()
        .is_not_found());
    let pane = client.pane_get("w1:p1").await.unwrap();
    assert_eq!(pane.agent, None);
    assert!(client
        .pane_process_info("w1:p1")
        .await
        .unwrap()
        .foreground_is_shell());
    // Nothing to exit any more.
    assert!(!fake.with_model(|model| model.exit_agent("w1:p1")));
    // The pane takes a new agent.
    client
        .agent_start(&start_params("worker-2", "w1:p1", &[]))
        .await
        .unwrap();
}

#[tokio::test]
async fn h8_a_pane_without_its_directory_is_listed_but_has_no_terminal() {
    let (fake, client) = start().await;
    client
        .agent_start(&start_params("worker-1", "w1:p1", &[]))
        .await
        .unwrap();
    assert!(fake.with_model(|model| model.set_restore_error("w1:p1", true)));

    // Listed, with restore_error, no agent.
    let snapshot = client.session_snapshot().await.unwrap();
    let pane = snapshot
        .panes
        .iter()
        .find(|pane| pane.pane_id == "w1:p1")
        .expect("still listed");
    assert_eq!(pane.restore_error.as_deref(), Some(RESTORE_ERROR_MESSAGE));
    assert_eq!(pane.agent_status, AgentStatus::Unknown);
    assert!(snapshot.agents.is_empty());
    // No terminal: read and process info answer pane_not_found.
    let read = client
        .pane_read(&PaneReadParams::visible("w1:p1"))
        .await
        .unwrap_err();
    assert_eq!(read.code(), Some(&ErrorCode::PaneNotFound));
    let info = client.pane_process_info("w1:p1").await.unwrap_err();
    assert_eq!(info.code(), Some(&ErrorCode::PaneNotFound));
    // pane.get works; so does a start's refusal and pane.close.
    assert!(client
        .pane_get("w1:p1")
        .await
        .unwrap()
        .restore_error
        .is_some());
    let start = client
        .agent_start(&start_params("worker-2", "w1:p1", &[]))
        .await
        .unwrap_err();
    assert_eq!(start.code(), Some(&ErrorCode::AgentPaneUnavailable));

    // Cleared: a fresh shell again.
    assert!(fake.with_model(|model| model.set_restore_error("w1:p1", false)));
    assert!(client
        .pane_process_info("w1:p1")
        .await
        .unwrap()
        .foreground_is_shell());
    assert!(fake.with_model(|model| model.set_restore_error("w1:p1", true)));
    client.pane_close("w1:p1").await.unwrap();
    assert!(!fake.with_model(|model| model.pane_exists("w1:p1")));
}

// ---------------------------------------------------------------------------
// The tab area a test sets
// ---------------------------------------------------------------------------

#[tokio::test]
async fn every_tab_is_laid_out_in_the_area_a_test_sets() {
    let (fake, client) = start().await;
    let first = client.pane_layout(Some("w1:p1")).await.unwrap();
    assert_eq!((first.area.width, first.area.height), (200, 50));
    fake.with_model(|m| m.set_area(400, 90));
    let split = client
        .pane_split(&PaneSplitParams::new("w1:p1", SplitDirection::Right))
        .await
        .unwrap();
    let layout = client.pane_layout(Some(&split.pane_id)).await.unwrap();
    assert_eq!((layout.area.width, layout.area.height), (400, 90));
    let rect = |id: &str| {
        layout
            .panes
            .iter()
            .find(|p| p.pane_id == id)
            .map(|p| (p.rect.x, p.rect.width, p.rect.height))
    };
    assert_eq!(rect("w1:p1"), Some((0, 200, 90)));
    assert_eq!(rect(&split.pane_id), Some((200, 200, 90)));
    // The snapshot reports the same geometry.
    let snap = client.session_snapshot().await.unwrap();
    let tab = snap
        .layouts
        .items
        .iter()
        .find(|l| l.tab_id == layout.tab_id)
        .unwrap();
    assert_eq!(tab.area, layout.area);
}

// ---------------------------------------------------------------------------
// completion_seq
// ---------------------------------------------------------------------------

#[tokio::test]
async fn completion_seq_marks_only_a_rest_that_follows_work() {
    // herdr 0.9.5 (`src/app/actions.rs`): coming to rest from `working`, or from `blocked`
    // once the agent has worked, is completed work and carries that change's
    // `state_change_seq`; a start, a start dialog, `unknown` and back, and a restart carry
    // none. A restored agent that works before it rests carries one, like any agent herdr
    // saw working. herd reads finished turns from it, so a fake that set it on every `idle`,
    // or on no restored agent, would hide exactly the false turns herd has to tell apart.
    let (mut fake, client) = start().await;
    fake.with_model(|m| m.add_agent("w1:p1", Some("worker-1"), "claude", AgentStatus::Idle));
    let read = || async { client.agent_get("worker-1").await.unwrap() };
    assert_eq!(read().await.completion_seq, None, "a start");
    // A start dialog answered: `blocked` before any work is no completed work.
    fake.set_agent_status("w1:p1", AgentStatus::Blocked);
    fake.set_agent_status("w1:p1", AgentStatus::Idle);
    assert_eq!(read().await.completion_seq, None, "a start dialog");
    fake.set_agent_status("w1:p1", AgentStatus::Working);
    assert_eq!(read().await.completion_seq, None, "working");
    fake.set_agent_status("w1:p1", AgentStatus::Done);
    let first = read().await;
    assert_eq!(first.completion_seq, Some(first.state_change_seq));
    // `done` seen becomes `idle`: the same finished turn.
    fake.set_agent_status("w1:p1", AgentStatus::Idle);
    assert_eq!(read().await.completion_seq, first.completion_seq);
    // herdr unsure for a moment: the turn is no longer the current rest.
    fake.set_agent_status("w1:p1", AgentStatus::Unknown);
    fake.set_agent_status("w1:p1", AgentStatus::Idle);
    assert_eq!(read().await.completion_seq, None, "unknown and back");
    // A question in the middle of a turn, then the rest: completed work, a higher number.
    fake.set_agent_status("w1:p1", AgentStatus::Working);
    fake.set_agent_status("w1:p1", AgentStatus::Blocked);
    fake.set_agent_status("w1:p1", AgentStatus::Idle);
    let second = read().await;
    assert_eq!(second.completion_seq, Some(second.state_change_seq));
    assert!(second.completion_seq > first.completion_seq);

    // A reconnect keeps it; a herdr restart starts the counter again and restores no turn.
    fake.stop().await;
    fake.restart().await.unwrap();
    assert_eq!(read().await.completion_seq, second.completion_seq);
    fake.restart_like_herdr().await.unwrap();
    fake.with_model(|m| m.add_agent("w1:p1", Some("worker-1"), "claude", AgentStatus::Idle));
    let restored = read().await;
    assert_eq!(restored.completion_seq, None, "a restored agent");
    assert!(restored.state_change_seq < second.state_change_seq);
    // A restored agent herdr first sees working (it loads its conversation) and then at
    // rest: completed work to herdr, which cannot tell a load from a turn.
    fake.restart_like_herdr().await.unwrap();
    fake.with_model(|m| m.add_agent("w1:p1", Some("worker-1"), "claude", AgentStatus::Working));
    assert_eq!(read().await.completion_seq, None, "loading");
    fake.set_agent_status("w1:p1", AgentStatus::Idle);
    let loaded = read().await;
    assert_eq!(loaded.completion_seq, Some(loaded.state_change_seq));

    // An older herdr reports none at all.
    fake.set_agent_status("w1:p1", AgentStatus::Working);
    fake.set_agent_status("w1:p1", AgentStatus::Idle);
    assert!(read().await.completion_seq.is_some());
    fake.with_model(|m| m.omit_completion_seq());
    assert_eq!(read().await.completion_seq, None, "an older herdr");
}

#[tokio::test]
async fn an_agent_that_works_before_it_is_ready_rests_with_a_completion_seq() {
    // A harness that loads a conversation when it is resumed shows `working` before it is
    // ready. herdr marks the rest it is ready in as completed work, though no turn was done.
    // herd's start must not count that rest, so the fake has to be able to show it: without
    // the switch a started agent goes straight to rest and carries no number.
    let (fake, client) = start().await;
    client
        .agent_start(&start_params("worker-1", "w1:p1", &[]))
        .await
        .unwrap();
    let plain = client.agent_get("worker-1").await.unwrap();
    assert!(!plain.launch_pending);
    assert_eq!(
        plain.completion_seq, None,
        "a start that goes straight to rest"
    );

    fake.with_model(|m| m.work_before_ready());
    let second = client
        .pane_split(&PaneSplitParams::new("w1:p1", SplitDirection::Right))
        .await
        .unwrap()
        .pane_id;
    let mut status = client
        .events_subscribe(vec![status_entry(&second)])
        .await
        .unwrap();
    client
        .agent_start(&start_params("worker-2", &second, &[]))
        .await
        .unwrap();
    let loaded = client.agent_get("worker-2").await.unwrap();
    assert!(!loaded.launch_pending);
    assert_eq!(loaded.agent_status, AgentStatus::Idle);
    assert_eq!(loaded.completion_seq, Some(loaded.state_change_seq));
    // Both changes went out, in order.
    assert_eq!(
        status_of(&next_event(&mut status).await),
        AgentStatus::Working
    );
    assert_eq!(status_of(&next_event(&mut status).await), AgentStatus::Idle);
}

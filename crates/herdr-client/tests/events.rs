//! `events.subscribe`: the subscription model, `events_lost`, reconnection.

use std::time::Duration;

use herdr_client::fake::{FakeHerdr, Reply};
use herdr_client::*;
use serde_json::json;

const SOON: Duration = Duration::from_secs(5);

async fn start() -> (FakeHerdr, Client) {
    let fake = FakeHerdr::start().await.expect("fake server");
    let client = fake.client();
    (fake, client)
}

async fn next(stream: &mut EventStream) -> Result<Event> {
    tokio::time::timeout(SOON, stream.next_event())
        .await
        .expect("an event or an error in time")
}

async fn signal(subscriber: &mut Subscriber) -> Result<Signal> {
    tokio::time::timeout(SOON, subscriber.next())
        .await
        .expect("a signal in time")
}

fn fast_retry(max_attempts: Option<u32>) -> ReconnectPolicy {
    ReconnectPolicy {
        initial_backoff: Duration::from_millis(5),
        max_backoff: Duration::from_millis(20),
        max_attempts,
        ..ReconnectPolicy::default()
    }
}

fn new_tab() -> TabCreateParams {
    TabCreateParams {
        label: Some("scratch".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn lifecycle_subscription_delivers_typed_events() {
    let (fake, client) = start().await;
    let mut stream = client
        .events_subscribe(Subscription::all_lifecycle())
        .await
        .unwrap();
    assert_eq!(fake.subscriber_count(), 1);

    // The request: one entry per lifecycle kind, dotted names.
    let request = fake.requests().pop().unwrap();
    assert_eq!(request.method, "events.subscribe");
    assert_eq!(request.id, stream.request_id());
    let entries = request.params["subscriptions"].as_array().unwrap();
    assert_eq!(entries.len(), 24);
    assert_eq!(entries[0], json!({ "type": "workspace.created" }));
    assert!(entries.contains(&json!({ "type": "layout.updated" })));
    assert!(!entries.contains(&json!({ "type": "pane.agent_status_changed" })));

    let created = client.tab_create(&new_tab()).await.unwrap();
    match next(&mut stream).await.unwrap() {
        Event::TabCreated { tab } => assert_eq!(tab.tab_id, created.tab.tab_id),
        other => panic!("expected tab_created, got {other:?}"),
    }
    match next(&mut stream).await.unwrap() {
        Event::PaneCreated { pane } => {
            assert_eq!(pane.pane_id, created.root_pane.pane_id);
            assert_eq!(pane.terminal_id, created.root_pane.terminal_id);
        }
        other => panic!("expected pane_created, got {other:?}"),
    }

    client.tab_move(&created.tab.tab_id, 0).await.unwrap();
    let event = next(&mut stream).await.unwrap();
    assert_eq!(event.name(), "tab_moved");
    assert_eq!(event.lifecycle_kind(), Some(LifecycleKind::TabMoved));
    match event {
        Event::TabMoved {
            tab_id,
            insert_index,
            tabs,
            ..
        } => {
            assert_eq!(tab_id, created.tab.tab_id);
            assert_eq!(insert_index, 0);
            assert_eq!(tabs[0].tab_id, created.tab.tab_id);
        }
        other => panic!("expected tab_moved, got {other:?}"),
    }

    client.tab_close(&created.tab.tab_id).await.unwrap();
    assert!(matches!(
        next(&mut stream).await.unwrap(),
        Event::TabClosed { .. }
    ));

    // Dropping the stream ends the subscription on the server.
    drop(stream);
    tokio::time::timeout(SOON, fake.wait_for_subscribers(0))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_subscription_only_gets_the_kinds_it_asked_for() {
    let (_fake, client) = start().await;
    let mut closes = client
        .events_subscribe(vec![Subscription::Lifecycle(LifecycleKind::TabClosed)])
        .await
        .unwrap();
    let created = client.tab_create(&new_tab()).await.unwrap();
    client
        .tab_rename(&created.tab.tab_id, "renamed")
        .await
        .unwrap();
    client.tab_close(&created.tab.tab_id).await.unwrap();
    // tab_created, pane_created and tab_renamed were not subscribed.
    match next(&mut closes).await.unwrap() {
        Event::TabClosed {
            tab_id,
            workspace_id,
        } => {
            assert_eq!(tab_id, created.tab.tab_id);
            assert_eq!(workspace_id, "w1");
        }
        other => panic!("expected tab_closed first, got {other:?}"),
    }
}

#[tokio::test]
async fn status_changes_need_a_per_pane_subscription() {
    let (fake, client) = start().await;
    let other_pane = client
        .tab_create(&new_tab())
        .await
        .unwrap()
        .root_pane
        .pane_id;
    fake.with_model(|model| {
        model.add_agent("w1:p1", Some("a"), "claude", AgentStatus::Idle);
        model.add_agent(&other_pane, Some("b"), "codex", AgentStatus::Idle);
    });

    // herdr has no global status subscription: the lifecycle set does not
    // contain one, so a lifecycle-only subscriber never sees a status change.
    let mut lifecycle = client
        .events_subscribe(Subscription::all_lifecycle())
        .await
        .unwrap();
    let mut any_status = client
        .events_subscribe(vec![Subscription::PaneAgentStatusChanged {
            pane_id: "w1:p1".into(),
            agent_status: None,
        }])
        .await
        .unwrap();
    assert_eq!(
        fake.requests().pop().unwrap().params,
        json!({ "subscriptions": [{ "type": "pane.agent_status_changed", "pane_id": "w1:p1" }] })
    );
    let mut only_blocked = client
        .events_subscribe(vec![Subscription::PaneAgentStatusChanged {
            pane_id: "w1:p1".into(),
            agent_status: Some(AgentStatus::Blocked),
        }])
        .await
        .unwrap();
    assert_eq!(
        fake.requests().pop().unwrap().params["subscriptions"][0]["agent_status"],
        "blocked"
    );

    // Another pane changes: nobody subscribed to it.
    assert_eq!(fake.set_agent_status(&other_pane, AgentStatus::Working), 0);
    // The watched pane changes.
    assert_eq!(fake.set_agent_status("w1:p1", AgentStatus::Working), 1);
    assert_eq!(fake.set_agent_status("w1:p1", AgentStatus::Blocked), 2);

    for expected in [AgentStatus::Working, AgentStatus::Blocked] {
        match next(&mut any_status).await.unwrap() {
            Event::PaneAgentStatusChanged(change) => {
                assert_eq!(change.pane_id, "w1:p1");
                assert_eq!(change.workspace_id, "w1");
                assert_eq!(change.agent_status, expected);
                assert_eq!(change.agent.as_deref(), Some("claude"));
            }
            other => panic!("expected a status change, got {other:?}"),
        }
    }
    match next(&mut only_blocked).await.unwrap() {
        Event::PaneAgentStatusChanged(change) => {
            assert_eq!(change.agent_status, AgentStatus::Blocked)
        }
        other => panic!("expected a status change, got {other:?}"),
    }

    // The lifecycle subscriber got nothing from all of this.
    client.tab_rename("w1:t1", "marker").await.unwrap();
    assert!(matches!(
        next(&mut lifecycle).await.unwrap(),
        Event::TabRenamed { .. }
    ));
}

#[tokio::test]
async fn one_missing_pane_rejects_the_whole_subscription() {
    let (fake, client) = start().await;
    let mut subscriptions = Subscription::all_lifecycle();
    subscriptions.push(Subscription::PaneAgentStatusChanged {
        pane_id: "w1:p404".into(),
        agent_status: None,
    });
    let error = client
        .events_subscribe(subscriptions.clone())
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::PaneNotFound));
    assert_eq!(fake.subscriber_count(), 0);

    // The reconnecting subscriber does not retry a request herdr rejects.
    let mut subscriber = Subscriber::with_policy(client.clone(), subscriptions, fast_retry(None));
    let error = signal(&mut subscriber).await.unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::PaneNotFound));
    assert!(!subscriber.is_connected());

    // Dropping the dead entry fixes it.
    subscriber.set_subscriptions(Subscription::all_lifecycle());
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { generation: 1 }
    ));
}

#[tokio::test]
async fn events_lost_ends_the_stream_with_a_recognisable_error() {
    let (fake, client) = start().await;
    let mut stream = client
        .events_subscribe(Subscription::all_lifecycle())
        .await
        .unwrap();
    client.tab_rename("w1:t1", "one").await.unwrap();
    assert!(matches!(
        next(&mut stream).await.unwrap(),
        Event::TabRenamed { .. }
    ));

    assert_eq!(fake.send_events_lost(), 1);
    let error = next(&mut stream).await.unwrap_err();
    assert!(error.is_events_lost(), "{error:?}");
    assert_eq!(error.code(), Some(&ErrorCode::EventsLost));
    assert!(error
        .to_string()
        .contains("resubscribe and resync with session.snapshot"));
    assert!(stream.is_finished());
    // herdr closes the connection after the error; the stream stays ended.
    assert!(matches!(
        next(&mut stream).await,
        Err(Error::ConnectionClosed { .. })
    ));
    assert!(matches!(
        next(&mut stream).await,
        Err(Error::ConnectionClosed { .. })
    ));
    tokio::time::timeout(SOON, fake.wait_for_subscribers(0))
        .await
        .unwrap();

    // Recovery as herdr documents it: subscribe again, then read the snapshot.
    let mut again = client
        .events_subscribe(Subscription::all_lifecycle())
        .await
        .unwrap();
    let snapshot = client.session_snapshot().await.unwrap();
    assert_eq!(snapshot.tabs[0].label, "one");
    client.tab_rename("w1:t1", "two").await.unwrap();
    assert!(matches!(
        next(&mut again).await.unwrap(),
        Event::TabRenamed { label, .. } if label == "two"
    ));
}

#[tokio::test]
async fn a_subscriber_that_falls_out_of_the_history_gets_events_lost() {
    // herdr's rule (`src/api/event_hub.rs:46-66`): a subscription is lost
    // when, at its next drain, events it has not seen are no longer in the
    // retained history. Here the history holds 3 events and the connection
    // drains only every 300 ms.
    let (fake, client) = start().await;
    fake.set_event_history_limit(Some(3));
    fake.set_drain_interval(Duration::from_millis(300));
    let mut stream = client
        .events_subscribe(vec![Subscription::Lifecycle(LifecycleKind::TabRenamed)])
        .await
        .unwrap();
    let mut kept_up = client
        .events_subscribe(vec![Subscription::Lifecycle(LifecycleKind::TabRenamed)])
        .await
        .unwrap();
    // Let both connections do their first drain, then stay within the limit.
    tokio::time::sleep(Duration::from_millis(50)).await;
    for n in 0..3 {
        client
            .tab_rename("w1:t1", &format!("fits-{n}"))
            .await
            .unwrap();
    }
    for stream in [&mut stream, &mut kept_up] {
        for n in 0..3 {
            assert!(matches!(
                next(stream).await.unwrap(),
                Event::TabRenamed { label, .. } if label == format!("fits-{n}")
            ));
        }
    }
    // Three events were exactly the limit: nothing was lost. Now four more
    // than fit happen between two drains.
    for n in 0..7 {
        client
            .tab_rename("w1:t1", &format!("burst-{n}"))
            .await
            .unwrap();
    }
    for stream in [&mut stream, &mut kept_up] {
        let error = next(stream).await.unwrap_err();
        assert!(error.is_events_lost(), "{error:?}");
        assert!(matches!(
            next(stream).await,
            Err(Error::ConnectionClosed { .. })
        ));
    }
    tokio::time::timeout(SOON, fake.wait_for_subscribers(0))
        .await
        .unwrap();
}

#[tokio::test]
async fn events_arrive_grouped_by_subscription_entry_not_in_emission_order() {
    // herdr drains the entries of a request one after the other and writes
    // all matches of an entry before the next entry
    // (`src/api/server.rs:963-990`). `tab.create` emits tab_created and then
    // pane_created; a subscriber that listed pane.created first gets the
    // pane event first.
    let (_fake, client) = start().await;
    let mut panes_first = client
        .events_subscribe(vec![
            Subscription::Lifecycle(LifecycleKind::PaneCreated),
            Subscription::Lifecycle(LifecycleKind::TabCreated),
        ])
        .await
        .unwrap();
    let mut tabs_first = client
        .events_subscribe(vec![
            Subscription::Lifecycle(LifecycleKind::TabCreated),
            Subscription::Lifecycle(LifecycleKind::PaneCreated),
        ])
        .await
        .unwrap();
    // One request, two events: both are in the history before any
    // connection drains again.
    client.tab_create(&new_tab()).await.unwrap();
    let mut names = Vec::new();
    for _ in 0..2 {
        names.push(next(&mut panes_first).await.unwrap().name());
    }
    assert_eq!(names, ["pane_created", "tab_created"]);
    let mut names = Vec::new();
    for _ in 0..2 {
        names.push(next(&mut tabs_first).await.unwrap().name());
    }
    assert_eq!(names, ["tab_created", "pane_created"]);

    // Within one entry the order of emission holds.
    let mut renames = client
        .events_subscribe(vec![Subscription::Lifecycle(LifecycleKind::TabRenamed)])
        .await
        .unwrap();
    for label in ["a", "b", "c"] {
        client.tab_rename("w1:t1", label).await.unwrap();
    }
    for expected in ["a", "b", "c"] {
        assert!(matches!(
            next(&mut renames).await.unwrap(),
            Event::TabRenamed { label, .. } if label == expected
        ));
    }
}

#[tokio::test]
async fn an_entry_listed_twice_delivers_twice() {
    let (_fake, client) = start().await;
    let mut stream = client
        .events_subscribe(vec![
            Subscription::Lifecycle(LifecycleKind::TabRenamed),
            Subscription::Lifecycle(LifecycleKind::TabClosed),
            Subscription::Lifecycle(LifecycleKind::TabRenamed),
        ])
        .await
        .unwrap();
    client.tab_rename("w1:t1", "twice").await.unwrap();
    for _ in 0..2 {
        assert!(matches!(
            next(&mut stream).await.unwrap(),
            Event::TabRenamed { label, .. } if label == "twice"
        ));
    }
    // And no third copy: the next event is the next rename, again twice.
    client.tab_rename("w1:t1", "again").await.unwrap();
    for _ in 0..2 {
        assert!(matches!(
            next(&mut stream).await.unwrap(),
            Event::TabRenamed { label, .. } if label == "again"
        ));
    }
}

#[tokio::test]
async fn a_filtered_status_subscription_reports_a_status_the_pane_already_has() {
    // herdr sends one event at once when the pane is already in the status
    // the subscription filters for (`src/api/subscriptions.rs:214-225`,
    // `:472-477`). A "wait until idle" that subscribes to an idle pane must
    // not wait for the next change.
    let (fake, client) = start().await;
    fake.with_model(|model| model.add_agent("w1:p1", Some("a"), "claude", AgentStatus::Idle));
    let status = |agent_status: Option<AgentStatus>| {
        vec![Subscription::PaneAgentStatusChanged {
            pane_id: "w1:p1".into(),
            agent_status,
        }]
    };

    let mut idle = client
        .events_subscribe(status(Some(AgentStatus::Idle)))
        .await
        .unwrap();
    match next(&mut idle).await.unwrap() {
        Event::PaneAgentStatusChanged(change) => {
            assert_eq!(change.pane_id, "w1:p1");
            assert_eq!(change.workspace_id, "w1");
            assert_eq!(change.agent_status, AgentStatus::Idle);
            assert_eq!(change.agent.as_deref(), Some("claude"));
        }
        other => panic!("expected the initial status event, got {other:?}"),
    }

    // Without a filter, or with a filter for another status, nothing is
    // sent until something changes.
    let mut any = client.events_subscribe(status(None)).await.unwrap();
    let mut blocked = client
        .events_subscribe(status(Some(AgentStatus::Blocked)))
        .await
        .unwrap();
    for stream in [&mut any, &mut blocked, &mut idle] {
        let quiet = tokio::time::timeout(Duration::from_millis(150), stream.next_event()).await;
        assert!(quiet.is_err(), "unexpected event {quiet:?}");
    }

    // A change into the filtered status is one event, not two.
    assert_eq!(fake.set_agent_status("w1:p1", AgentStatus::Blocked), 2);
    for stream in [&mut any, &mut blocked] {
        assert!(matches!(
            next(stream).await.unwrap(),
            Event::PaneAgentStatusChanged(change) if change.agent_status == AgentStatus::Blocked
        ));
        let quiet = tokio::time::timeout(Duration::from_millis(100), stream.next_event()).await;
        assert!(quiet.is_err(), "unexpected event {quiet:?}");
    }
    let quiet = tokio::time::timeout(Duration::from_millis(100), idle.next_event()).await;
    assert!(quiet.is_err(), "unexpected event {quiet:?}");

    // The initial event is sent once per subscription: a new subscription
    // for the status the pane has now gets its own.
    let mut blocked_again = client
        .events_subscribe(status(Some(AgentStatus::Blocked)))
        .await
        .unwrap();
    assert!(matches!(
        next(&mut blocked_again).await.unwrap(),
        Event::PaneAgentStatusChanged(change) if change.agent_status == AgentStatus::Blocked
    ));
    let quiet = tokio::time::timeout(Duration::from_millis(100), blocked_again.next_event()).await;
    assert!(quiet.is_err(), "unexpected event {quiet:?}");
}

#[tokio::test]
async fn a_status_subscription_also_fires_when_only_the_presentation_changes() {
    // herdr compares title, display agent and state labels as well as the
    // status (`src/api/subscriptions.rs:505-515`): an event can carry the
    // status the pane already had.
    let (fake, client) = start().await;
    fake.with_model(|model| model.add_agent("w1:p1", Some("a"), "claude", AgentStatus::Working));
    let mut any = client
        .events_subscribe(vec![Subscription::PaneAgentStatusChanged {
            pane_id: "w1:p1".into(),
            agent_status: None,
        }])
        .await
        .unwrap();
    let mut idle_only = client
        .events_subscribe(vec![Subscription::PaneAgentStatusChanged {
            pane_id: "w1:p1".into(),
            agent_status: Some(AgentStatus::Idle),
        }])
        .await
        .unwrap();
    let report = |params: PaneReportMetadataParams| {
        let client = client.clone();
        async move { client.pane_report_metadata(&params).await.unwrap() }
    };
    let metadata = || PaneReportMetadataParams {
        pane_id: "w1:p1".into(),
        source: "user:test".into(),
        ..Default::default()
    };

    report(PaneReportMetadataParams {
        title: Some("Reviewing".into()),
        ..metadata()
    })
    .await;
    match next(&mut any).await.unwrap() {
        Event::PaneAgentStatusChanged(change) => {
            assert_eq!(change.agent_status, AgentStatus::Working);
            assert_eq!(change.title.as_deref(), Some("Reviewing"));
        }
        other => panic!("expected a status event, got {other:?}"),
    }

    report(PaneReportMetadataParams {
        state_labels: [("phase".to_owned(), "tests".to_owned())].into(),
        ..metadata()
    })
    .await;
    match next(&mut any).await.unwrap() {
        Event::PaneAgentStatusChanged(change) => {
            assert_eq!(change.agent_status, AgentStatus::Working);
            assert_eq!(change.state_labels["phase"], "tests");
        }
        other => panic!("expected a status event, got {other:?}"),
    }

    // Tokens are not part of the presentation: no event.
    report(PaneReportMetadataParams {
        tokens: [("model".to_owned(), Some("m".to_owned()))].into(),
        ..metadata()
    })
    .await;
    let quiet = tokio::time::timeout(Duration::from_millis(150), any.next_event()).await;
    assert!(quiet.is_err(), "unexpected event {quiet:?}");

    // The filter still applies: the pane is working, not idle.
    let quiet = tokio::time::timeout(Duration::from_millis(50), idle_only.next_event()).await;
    assert!(quiet.is_err(), "unexpected event {quiet:?}");
    // A status that herdr detects without an API call is seen as well.
    fake.with_model(|model| model.add_agent("w1:p1", Some("a"), "claude", AgentStatus::Idle));
    for stream in [&mut any, &mut idle_only] {
        assert!(matches!(
            next(stream).await.unwrap(),
            Event::PaneAgentStatusChanged(change) if change.agent_status == AgentStatus::Idle
        ));
    }
}

#[tokio::test]
async fn closing_a_pane_reports_the_new_layout_of_its_tab() {
    let (_fake, client) = start().await;
    let split = client
        .pane_split(&PaneSplitParams::new("w1:p1", SplitDirection::Right))
        .await
        .unwrap();
    let mut stream = client
        .events_subscribe(vec![
            Subscription::Lifecycle(LifecycleKind::PaneClosed),
            Subscription::Lifecycle(LifecycleKind::LayoutUpdated),
        ])
        .await
        .unwrap();
    client.pane_close(&split.pane_id).await.unwrap();
    assert!(matches!(
        next(&mut stream).await.unwrap(),
        Event::PaneClosed { pane_id, .. } if pane_id == split.pane_id
    ));
    match next(&mut stream).await.unwrap() {
        Event::LayoutUpdated { layout } => {
            assert_eq!(layout.tab_id, "w1:t1");
            assert_eq!(layout.panes.len(), 1);
            assert!(layout.splits.is_empty());
        }
        other => panic!("expected layout_updated, got {other:?}"),
    }
}

#[tokio::test]
async fn a_server_that_drops_every_subscription_is_not_hammered() {
    // The server accepts each subscription and closes it right away. With
    // the default policy (100 ms, doubling) one second may see subscribes
    // at about 0, 100, 300 and 700 ms. Without backoff this loop ran
    // thousands of times a second, each followed by a session.snapshot.
    let (fake, client) = start().await;
    fake.set_subscription_lifetime(Some(Duration::ZERO));
    let mut subscriber = Subscriber::new(client.clone(), Subscription::all_lifecycle());
    let mut subscribed = 0u32;
    let mut lost = 0u32;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        match tokio::time::timeout_at(deadline, subscriber.next()).await {
            Ok(Ok(Signal::Subscribed { .. })) => subscribed += 1,
            Ok(Ok(Signal::Lost(error))) => {
                assert!(matches!(error, Error::ConnectionClosed { .. }), "{error:?}");
                lost += 1;
            }
            Ok(other) => panic!("unexpected {other:?}"),
            Err(_) => break,
        }
    }
    let requests = fake
        .request_methods()
        .iter()
        .filter(|method| *method == "events.subscribe")
        .count();
    assert!(
        (3..=5).contains(&subscribed),
        "{subscribed} subscriptions in one second"
    );
    assert!((3..=5).contains(&requests), "{requests} subscribe requests");
    assert!(lost >= subscribed - 1 && lost <= subscribed);

    // Once the server behaves and an event arrives, the wait is back to the
    // start.
    fake.set_subscription_lifetime(None);
    loop {
        if let Signal::Subscribed { .. } = signal(&mut subscriber).await.unwrap() {
            break;
        }
    }
    client.tab_rename("w1:t1", "healthy").await.unwrap();
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Event(Event::TabRenamed { .. })
    ));
    fake.close_subscribers();
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Lost(_)
    ));
    let wait = subscriber
        .retry_in()
        .expect("a wait after a lost subscription");
    assert!(wait <= Duration::from_millis(100), "{wait:?}");
}

#[tokio::test]
async fn the_wait_between_attempts_doubles_and_survives_a_cancelled_call() {
    let (fake, client) = start().await;
    fake.set_subscription_lifetime(Some(Duration::ZERO));
    let policy = ReconnectPolicy {
        initial_backoff: Duration::from_millis(200),
        max_backoff: Duration::from_millis(400),
        ..ReconnectPolicy::default()
    };
    let mut subscriber = Subscriber::with_policy(client, Subscription::all_lifecycle(), policy);
    let subscribes = |fake: &FakeHerdr| {
        fake.request_methods()
            .iter()
            .filter(|method| *method == "events.subscribe")
            .count()
    };

    // The first subscription is immediate.
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { generation: 1 }
    ));
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Lost(_)
    ));
    assert_eq!(subscribes(&fake), 1);

    // Calling again and giving up early (as a `select!` would) does not
    // subscribe, and does not restart or shorten the wait.
    let before = subscriber.retry_in().unwrap();
    assert!(before > Duration::from_millis(100), "{before:?}");
    for _ in 0..2 {
        let cancelled = tokio::time::timeout(Duration::from_millis(10), subscriber.next()).await;
        assert!(cancelled.is_err());
    }
    assert_eq!(subscribes(&fake), 1);
    let after = subscriber.retry_in().unwrap();
    assert!(after < before, "{before:?} -> {after:?}");

    // The second attempt comes after 200 ms, the third 400 ms later, and
    // the wait stays at the maximum after that.
    let started = tokio::time::Instant::now();
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { generation: 2 }
    ));
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Lost(_)
    ));
    let wait = subscriber.retry_in().unwrap();
    assert!(
        wait > Duration::from_millis(300) && wait <= Duration::from_millis(400),
        "{wait:?}"
    );
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { generation: 3 }
    ));
    assert!(started.elapsed() >= Duration::from_millis(400));
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Lost(_)
    ));
    let wait = subscriber.retry_in().unwrap();
    assert!(wait <= Duration::from_millis(400), "{wait:?}");
    assert_eq!(subscribes(&fake), 3);
}

#[tokio::test]
async fn a_subscription_that_stayed_open_counts_as_stable() {
    // No event, but the subscription lived longer than `stable_after`: the
    // wait starts over instead of doubling.
    let (fake, client) = start().await;
    let policy = ReconnectPolicy {
        initial_backoff: Duration::from_millis(40),
        max_backoff: Duration::from_secs(5),
        stable_after: Duration::from_millis(150),
        max_attempts: None,
    };
    let mut subscriber = Subscriber::with_policy(client, Subscription::all_lifecycle(), policy);
    fake.set_subscription_lifetime(Some(Duration::ZERO));
    for _ in 0..3 {
        assert!(matches!(
            signal(&mut subscriber).await.unwrap(),
            Signal::Subscribed { .. }
        ));
        assert!(matches!(
            signal(&mut subscriber).await.unwrap(),
            Signal::Lost(_)
        ));
    }
    // Three short-lived subscriptions: the wait has grown to 160 ms.
    let grown = subscriber.retry_in().unwrap();
    assert!(grown > Duration::from_millis(100), "{grown:?}");

    fake.set_subscription_lifetime(Some(Duration::from_millis(250)));
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { .. }
    ));
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Lost(_)
    ));
    let reset = subscriber.retry_in().unwrap();
    assert!(reset <= Duration::from_millis(40), "{reset:?}");
}

#[tokio::test]
async fn the_subscriber_resubscribes_after_events_lost() {
    let (fake, client) = start().await;
    let mut subscriber = Subscriber::with_policy(
        client.clone(),
        Subscription::all_lifecycle(),
        fast_retry(None),
    );
    assert_eq!(subscriber.generation(), 0);
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { generation: 1 }
    ));
    assert!(subscriber.is_connected());

    client.tab_rename("w1:t1", "before").await.unwrap();
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Event(Event::TabRenamed { label, .. }) if label == "before"
    ));

    fake.send_events_lost();
    match signal(&mut subscriber).await.unwrap() {
        Signal::Lost(error) => assert!(error.is_events_lost(), "{error:?}"),
        other => panic!("expected Lost, got {other:?}"),
    }
    assert!(!subscriber.is_connected());

    // The next call subscribes again and says so; the caller resyncs.
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { generation: 2 }
    ));
    assert_eq!(fake.subscriber_count(), 1);
    let subscribes = fake
        .request_methods()
        .iter()
        .filter(|method| *method == "events.subscribe")
        .count();
    assert_eq!(subscribes, 2);
    let snapshot = client.session_snapshot().await.unwrap();
    assert_eq!(snapshot.tabs[0].label, "before");

    client.tab_rename("w1:t1", "after").await.unwrap();
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Event(Event::TabRenamed { label, .. }) if label == "after"
    ));
    assert_eq!(subscriber.generation(), 2);
}

#[tokio::test]
async fn the_subscriber_survives_a_server_restart() {
    let (mut fake, client) = start().await;
    let mut subscriber = Subscriber::with_policy(
        client.clone(),
        Subscription::all_lifecycle(),
        fast_retry(None),
    );
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { generation: 1 }
    ));

    fake.stop().await;
    match signal(&mut subscriber).await.unwrap() {
        Signal::Lost(error) => {
            assert!(matches!(error, Error::ConnectionClosed { .. }), "{error:?}")
        }
        other => panic!("expected Lost, got {other:?}"),
    }

    // While the server is down the subscriber keeps trying.
    let waiting = tokio::time::timeout(Duration::from_millis(150), subscriber.next()).await;
    assert!(waiting.is_err(), "subscribed although the server is down");
    assert!(matches!(client.ping().await, Err(Error::Connect { .. })));

    fake.restart().await.unwrap();
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { generation: 2 }
    ));
    client.tab_rename("w1:t1", "back").await.unwrap();
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Event(Event::TabRenamed { .. })
    ));
}

#[tokio::test]
async fn the_subscriber_gives_up_after_max_attempts() {
    let (mut fake, client) = start().await;
    fake.stop().await;
    let mut subscriber =
        Subscriber::with_policy(client, Subscription::all_lifecycle(), fast_retry(Some(3)));
    let error = signal(&mut subscriber).await.unwrap_err();
    assert!(matches!(error, Error::Connect { .. }), "{error:?}");
    // Trying again later is allowed.
    fake.restart().await.unwrap();
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { generation: 1 }
    ));
}

#[tokio::test]
async fn subscribing_retries_through_a_busy_server() {
    let (fake, client) = start().await;
    // herdr can report events_lost or server_unavailable while a
    // subscription is being set up; both are worth another try.
    fake.script(
        "events.subscribe",
        Reply::error("events_lost", "fell behind during setup"),
    );
    fake.script(
        "events.subscribe",
        Reply::error("server_unavailable", "event history is unavailable"),
    );
    fake.script("events.subscribe", Reply::Close);
    let mut subscriber =
        Subscriber::with_policy(client, Subscription::all_lifecycle(), fast_retry(None));
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { generation: 1 }
    ));
    assert_eq!(fake.request_methods().len(), 4);
}

#[tokio::test]
async fn unknown_events_and_stray_lines_do_not_end_the_stream() {
    let (fake, client) = start().await;
    let mut stream = client
        .events_subscribe(Subscription::all_lifecycle())
        .await
        .unwrap();

    // An event kind from a newer herdr.
    fake.emit_raw_line(
        r#"{"event":"pane_teleported","data":{"type":"pane_teleported","pane_id":"w1:p1"}}"#,
    );
    match next(&mut stream).await.unwrap() {
        Event::Other { event, data } => {
            assert_eq!(event, "pane_teleported");
            assert_eq!(data["pane_id"], "w1:p1");
        }
        other => panic!("expected an untyped event, got {other:?}"),
    }

    // Garbage: reported, and the stream goes on.
    fake.emit_raw_line("%%% not json %%%");
    assert!(matches!(
        next(&mut stream).await,
        Err(Error::Protocol { .. })
    ));
    assert!(!stream.is_finished());
    // The same for a line that is not valid UTF-8.
    fake.emit_raw_bytes(b"\xff\xfe not text\n");
    assert!(matches!(
        next(&mut stream).await,
        Err(Error::Protocol { detail, .. }) if detail.contains("UTF-8")
    ));
    assert!(!stream.is_finished());
    // Blank lines and a repeated acknowledgement are skipped.
    fake.emit_raw_line("");
    fake.emit_raw_line(r#"{"id":"x","result":{"type":"subscription_started"}}"#);
    client.tab_rename("w1:t1", "still here").await.unwrap();
    assert!(matches!(
        next(&mut stream).await.unwrap(),
        Event::TabRenamed { .. }
    ));

    // The reconnecting subscriber skips garbage and counts it.
    let mut subscriber = Subscriber::new(client.clone(), Subscription::all_lifecycle());
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Subscribed { .. }
    ));
    fake.emit_raw_line("%%% not json %%%");
    client.tab_rename("w1:t1", "after garbage").await.unwrap();
    assert!(matches!(
        signal(&mut subscriber).await.unwrap(),
        Signal::Event(Event::TabRenamed { label, .. }) if label == "after garbage"
    ));
    assert_eq!(subscriber.skipped_lines(), 1);
}

#[tokio::test]
async fn waiting_for_an_event_can_be_cancelled_without_losing_data() {
    let (fake, client) = start().await;
    let mut stream = client
        .events_subscribe(Subscription::all_lifecycle())
        .await
        .unwrap();
    let line = r#"{"event":"tab_closed","data":{"type":"tab_closed","tab_id":"w1:t7","workspace_id":"w1"}}"#;
    let (head, tail) = line.split_at(30);

    // Half a line arrives, and the wait is cancelled (as in a `select!`).
    fake.emit_raw_bytes(head.as_bytes());
    let cancelled = tokio::time::timeout(Duration::from_millis(100), stream.next_event()).await;
    assert!(cancelled.is_err());
    // The rest arrives; the next wait gets the whole event.
    fake.emit_raw_bytes(format!("{tail}\n").as_bytes());
    assert!(matches!(
        next(&mut stream).await.unwrap(),
        Event::TabClosed { tab_id, .. } if tab_id == "w1:t7"
    ));
}

#[tokio::test]
async fn a_dropped_connection_is_reported_as_closed() {
    let (fake, client) = start().await;
    let mut stream = client
        .events_subscribe(Subscription::all_lifecycle())
        .await
        .unwrap();
    assert_eq!(fake.close_subscribers(), 1);
    let error = next(&mut stream).await.unwrap_err();
    assert!(matches!(error, Error::ConnectionClosed { .. }), "{error:?}");
    assert!(!error.is_events_lost());
    assert!(error.is_server_unavailable());
}

#[tokio::test]
async fn subscribing_fails_cleanly() {
    let (mut fake, client) = start().await;

    // An older server that does not know a subscription type.
    fake.script(
        "events.subscribe",
        Reply::error(
            "invalid_request",
            "invalid request: unknown variant `layout.updated`, expected one of `pane.created`",
        ),
    );
    let error = client
        .events_subscribe(Subscription::all_lifecycle())
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::InvalidRequest));
    // The method exists; it is the entry the server does not know.
    assert!(!error.is_unsupported_method());

    fake.script("events.subscribe", Reply::Result(json!({ "type": "ok" })));
    assert!(matches!(
        client.events_subscribe(Subscription::all_lifecycle()).await,
        Err(Error::UnexpectedResult { .. })
    ));

    fake.remove_method("events.subscribe");
    let error = client
        .events_subscribe(Subscription::all_lifecycle())
        .await
        .unwrap_err();
    assert!(error.is_unsupported_method());

    fake.stop().await;
    assert!(matches!(
        client.events_subscribe(Subscription::all_lifecycle()).await,
        Err(Error::Connect { .. })
    ));
}

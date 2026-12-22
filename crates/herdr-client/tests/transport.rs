//! Framing and failure modes of a single request.

use std::time::{Duration, Instant};

use herdr_client::fake::{FakeHerdr, Reply};
use herdr_client::*;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn start() -> (FakeHerdr, Client) {
    let fake = FakeHerdr::start().await.expect("fake server");
    let client = fake.client();
    (fake, client)
}

fn quick(fake: &FakeHerdr, request_timeout: Duration) -> Client {
    Client::with_config(
        fake.socket_path(),
        ClientConfig {
            request_timeout,
            ..ClientConfig::default()
        },
    )
}

#[tokio::test]
async fn the_wire_format_is_one_json_object_per_line() {
    // Talk to the fake without the client, to pin the bytes.
    let fake = FakeHerdr::start().await.unwrap();
    let mut stream = tokio::net::UnixStream::connect(fake.socket_path())
        .await
        .unwrap();
    stream
        .write_all(b"{\"id\":\"req_1\",\"method\":\"ping\",\"params\":{}}\n")
        .await
        .unwrap();
    let mut lines = BufReader::new(stream).lines();
    let line = lines.next_line().await.unwrap().unwrap();
    let response: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["id"], "req_1");
    assert_eq!(response["result"]["type"], "pong");
    // One request per connection: the server closes after the response.
    assert_eq!(lines.next_line().await.unwrap(), None);

    // And the client writes exactly that shape.
    let line = wire::encode_request("req_1", "ping", &Empty {}).unwrap();
    assert_eq!(line, r#"{"id":"req_1","method":"ping","params":{}}"#);
    assert!(!line.contains('\n'));
}

#[tokio::test]
async fn every_request_uses_its_own_connection_and_id() {
    let (fake, client) = start().await;
    for _ in 0..5 {
        client.ping().await.unwrap();
    }
    let clone = client.clone();
    clone.agent_list().await.unwrap();
    let ids: Vec<String> = fake
        .requests()
        .into_iter()
        .map(|request| request.id)
        .collect();
    assert_eq!(
        ids,
        [
            "herdr-client:1",
            "herdr-client:2",
            "herdr-client:3",
            "herdr-client:4",
            "herdr-client:5",
            "herdr-client:6"
        ]
    );

    let named = Client::with_config(
        fake.socket_path(),
        ClientConfig {
            id_prefix: "herdd".into(),
            ..ClientConfig::default()
        },
    );
    named.ping().await.unwrap();
    assert_eq!(fake.requests().last().unwrap().id, "herdd:1");
    assert_eq!(named.socket_path(), fake.socket_path());
}

#[tokio::test]
async fn many_requests_at_once() {
    let (fake, client) = start().await;
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..64 {
        let client = client.clone();
        tasks.spawn(async move {
            client
                .session_snapshot()
                .await
                .map(|snapshot| snapshot.panes.len())
        });
    }
    let mut done = 0;
    while let Some(result) = tasks.join_next().await {
        assert_eq!(result.unwrap().unwrap(), 1);
        done += 1;
    }
    assert_eq!(done, 64);
    assert_eq!(fake.requests().len(), 64);
}

#[tokio::test]
async fn no_server_behind_the_socket() {
    let (mut fake, client) = start().await;
    fake.stop().await;
    let error = client.ping().await.unwrap_err();
    assert!(matches!(error, Error::Connect { .. }), "{error:?}");
    assert!(error.is_server_unavailable());
    assert!(error.to_string().contains("cannot connect to herdr socket"));

    let nowhere = Client::new("/nonexistent/herdr-client-test/herdr.sock");
    assert!(matches!(nowhere.ping().await, Err(Error::Connect { .. })));

    // The same client works again once the server is back.
    fake.restart().await.unwrap();
    client.ping().await.unwrap();
}

#[tokio::test]
async fn a_server_that_never_answers_times_out() {
    let (fake, _) = start().await;
    let client = quick(&fake, Duration::from_millis(100));
    fake.script("agent.list", Reply::Hang);
    let started = Instant::now();
    let error = client.agent_list().await.unwrap_err();
    match &error {
        Error::Timeout { method, after } => {
            assert_eq!(method, "agent.list");
            assert_eq!(*after, Duration::from_millis(100));
        }
        other => panic!("expected a timeout, got {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(2));

    // A slow answer inside the limit is fine.
    fake.script(
        "agent.list",
        Reply::Delay(
            Duration::from_millis(20),
            Box::new(Reply::Result(json!({ "type": "agent_list", "agents": [] }))),
        ),
    );
    assert!(client.agent_list().await.unwrap().is_empty());
}

#[tokio::test]
async fn agent_prompt_wait_extends_the_client_timeout() {
    let (fake, _) = start().await;
    let client = quick(&fake, Duration::from_millis(100));
    fake.with_model(|model| model.add_agent("w1:p1", Some("worker"), "claude", AgentStatus::Idle));
    let result = json!({
        "type": "agent_prompted",
        "agent": { "terminal_id": "term_1", "workspace_id": "w1", "tab_id": "w1:t1", "pane_id": "w1:p1" },
    });
    let slow = || {
        Reply::Delay(
            Duration::from_millis(400),
            Box::new(Reply::Result(result.clone())),
        )
    };
    let params = |wait: Option<AgentPromptWait>| AgentPromptParams {
        target: "worker".into(),
        text: "go".into(),
        wait,
    };

    // Without a wait the request timeout applies.
    fake.script("agent.prompt", slow());
    assert!(matches!(
        client.agent_prompt(&params(None)).await,
        Err(Error::Timeout { .. })
    ));
    // With `wait.timeout_ms` the client waits that long plus a margin.
    fake.script("agent.prompt", slow());
    let wait = AgentPromptWait {
        until: vec![AgentStatus::Done],
        timeout_ms: Some(1000),
    };
    client
        .agent_prompt(&params(Some(wait.clone())))
        .await
        .unwrap();
    // An explicit limit wins.
    fake.script("agent.prompt", slow());
    assert!(matches!(
        client
            .agent_prompt_with_timeout(&params(Some(wait)), Duration::from_millis(50))
            .await,
        Err(Error::Timeout { .. })
    ));
}

#[tokio::test]
async fn a_closed_connection_and_broken_lines() {
    let (fake, client) = start().await;

    fake.script("ping", Reply::Close);
    let error = client.ping().await.unwrap_err();
    assert!(
        matches!(&error, Error::ConnectionClosed { method } if method == "ping"),
        "{error:?}"
    );
    assert!(error.is_server_unavailable());

    fake.script("ping", Reply::RawLine("this is not json".into()));
    let error = client.ping().await.unwrap_err();
    assert!(
        matches!(&error, Error::Protocol { detail, .. } if detail.contains("not JSON")),
        "{error:?}"
    );

    fake.script("ping", Reply::RawLine(r#"{"hello":"world"}"#.into()));
    let error = client.ping().await.unwrap_err();
    assert!(
        matches!(&error, Error::Protocol { detail, .. } if detail.contains("neither a response nor an event")),
        "{error:?}"
    );

    // An answer to some other request.
    fake.script(
        "ping",
        Reply::RawLine(r#"{"id":"someone-else","result":{"type":"pong"}}"#.into()),
    );
    let error = client.ping().await.unwrap_err();
    assert!(
        matches!(&error, Error::Protocol { detail, .. } if detail.contains("does not match")),
        "{error:?}"
    );

    // An event where a response belongs.
    fake.script(
        "ping",
        Reply::RawLine(
            r#"{"event":"tab_closed","data":{"type":"tab_closed","tab_id":"w1:t1"}}"#.into(),
        ),
    );
    let error = client.ping().await.unwrap_err();
    assert!(
        matches!(&error, Error::Protocol { detail, .. } if detail.contains("instead of a response")),
        "{error:?}"
    );

    // After all that the client still works.
    client.ping().await.unwrap();
}

#[tokio::test]
async fn oversized_lines_are_refused_on_both_sides() {
    let (fake, _) = start().await;
    let client = Client::with_config(
        fake.socket_path(),
        ClientConfig {
            max_line_bytes: 512,
            ..ClientConfig::default()
        },
    );
    fake.with_model(|model| model.set_screen("w1:p1", &"x".repeat(4096)));
    let error = client
        .pane_read(&PaneReadParams::visible("w1:p1"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::ResponseTooLarge { method, limit: 512 } if method == "pane.read"),
        "{error:?}"
    );
    // Small answers still fit.
    client.ping().await.unwrap();

    // herdr accepts request lines up to 1 MiB; a longer one is not sent.
    let client = fake.client();
    fake.clear_requests();
    let error = client
        .pane_send_text("w1:p1", &"y".repeat(wire::MAX_REQUEST_LINE_BYTES))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::RequestTooLarge { .. }), "{error:?}");
    assert!(fake.requests().is_empty());
    client
        .pane_send_text("w1:p1", &"y".repeat(100_000))
        .await
        .unwrap();
}

#[tokio::test]
async fn error_responses_keep_code_and_message() {
    let (_fake, client) = start().await;
    let error = client.pane_get("w1:p404").await.unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::PaneNotFound));
    assert!(error.is_not_found());
    assert!(
        !error.is_events_lost() && !error.is_unsupported_method() && !error.is_server_unavailable()
    );
    assert_eq!(
        error.to_string(),
        "herdr error: pane.get: pane w1:p404 not found (pane_not_found)"
    );

    // herdr answers undecodable lines with an empty id; the client reports
    // the error instead of complaining about the id.
    let error = client
        .call_raw("pane.get", json!({ "pane": "typo" }))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::InvalidRequest));
    assert!(
        error.to_string().contains("missing field `pane_id`"),
        "{error}"
    );
}

#[tokio::test]
async fn server_unavailable_is_reported_as_such() {
    let (fake, client) = start().await;
    fake.script(
        "ping",
        Reply::error("server_unavailable", "server is shutting down"),
    );
    let error = client.ping().await.unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::ServerUnavailable));
    assert!(error.is_server_unavailable());
}

#[tokio::test]
async fn errors_say_whether_the_request_may_have_run() {
    let (mut fake, _) = start().await;
    let client = quick(&fake, Duration::from_millis(100));
    let type_it = || client.pane_send_text("w1:p1", "wake up");

    // No answer in time: herdr may have typed the text or not.
    fake.script("pane.send_text", Reply::Hang);
    let error = type_it().await.unwrap_err();
    assert!(matches!(error, Error::Timeout { .. }), "{error:?}");
    assert!(error.is_outcome_unknown());

    // The connection dropped after the request was written.
    fake.script("pane.send_text", Reply::Close);
    let error = type_it().await.unwrap_err();
    assert!(matches!(error, Error::ConnectionClosed { .. }), "{error:?}");
    assert!(error.is_outcome_unknown());

    // An answer that cannot be read as a response.
    fake.script("pane.send_text", Reply::RawLine("garbage".into()));
    let error = type_it().await.unwrap_err();
    assert!(matches!(error, Error::Protocol { .. }), "{error:?}");
    assert!(error.is_outcome_unknown());

    // herdr answered: it refused, so nothing was typed.
    let error = client.pane_send_text("w1:p404", "x").await.unwrap_err();
    assert!(error.is_not_found());
    assert!(!error.is_outcome_unknown());

    // herdr answered with a success this client cannot read: it DID run.
    fake.script(
        "pane.send_text",
        Reply::Result(json!({ "type": "typed", "bytes": 7 })),
    );
    let error = type_it().await.unwrap_err();
    assert!(matches!(error, Error::UnexpectedResult { .. }), "{error:?}");
    assert!(!error.is_outcome_unknown());

    // Too large to send, and no server: nothing left the client.
    let huge = "x".repeat(wire::MAX_REQUEST_LINE_BYTES);
    let error = client.pane_send_text("w1:p1", &huge).await.unwrap_err();
    assert!(matches!(error, Error::RequestTooLarge { .. }), "{error:?}");
    assert!(!error.is_outcome_unknown());
    fake.stop().await;
    let error = type_it().await.unwrap_err();
    assert!(matches!(error, Error::Connect { .. }), "{error:?}");
    assert!(!error.is_outcome_unknown());

    // Only the text of the timed-out call can be in the pane, and at most
    // once: the client never repeats a request by itself.
    let typed = fake.with_model(|model| model.screen("w1:p1").unwrap().to_owned());
    assert!(typed.is_empty(), "{typed:?}");
    let sent = fake
        .request_methods()
        .iter()
        .filter(|method| *method == "pane.send_text")
        .count();
    assert_eq!(sent, 5, "one request per call, no retries");
}

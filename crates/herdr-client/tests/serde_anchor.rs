//! Pins the serde behaviour the capability probe depends on.
//!
//! herdr decodes a request line into
//! `Request { id, #[serde(flatten)] method: Method }` with
//! `#[serde(tag = "method", content = "params")] enum Method`
//! (`src/api/schema.rs:35-47`) and answers a decode failure with
//! `invalid request: {serde error}` (`src/api/server.rs:350-373`).
//!
//! This test rebuilds that exact shape with a small enum and checks what
//! serde says for an unknown method and for undecodable params. It also
//! checks that the fake server words its errors the same way, so the probe
//! tests run against the real message format. Whether a real herdr 0.9.5
//! answers like this is a live check.

use herdr_client::fake::FakeHerdr;
use herdr_client::{
    parse_method_listing, Error, ErrorCode, Subscription, PROBE_METHOD, VENDORED_SCHEMA_JSON,
};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Deserialize)]
struct Empty {}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct TabMoveParams {
    tab_id: String,
    insert_index: usize,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct Request {
    id: String,
    #[serde(flatten)]
    method: Method,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "method", content = "params")]
#[allow(dead_code)]
enum Method {
    #[serde(rename = "ping")]
    Ping(Empty),
    #[serde(rename = "server.stop")]
    ServerStop(Empty),
    #[serde(rename = "tab.move")]
    TabMove(TabMoveParams),
}

fn decode_error(line: &str) -> String {
    serde_json::from_str::<Request>(line)
        .unwrap_err()
        .to_string()
}

#[test]
fn unknown_method_error_lists_every_method() {
    let line = r#"{"id":"1","method":"herdr_client.capability_probe","params":{}}"#;
    let message = decode_error(line);
    // serde_json appends the position of the end of the line.
    assert_eq!(
        message,
        format!(
            "unknown variant `herdr_client.capability_probe`, expected one of `ping`, `server.stop`, `tab.move` at line 1 column {}",
            line.len()
        )
    );
    assert_eq!(
        parse_method_listing(&format!("invalid request: {message}")).unwrap(),
        vec!["ping", "server.stop", "tab.move"]
    );
}

#[test]
fn undecodable_params_fail_before_dispatch_with_a_different_message() {
    let message = decode_error(r#"{"id":"1","method":"tab.move","params":0}"#);
    assert!(message.contains("invalid type: integer `0`"), "{message}");
    assert!(!message.contains("unknown variant"), "{message}");
    // Even a method whose params are all optional rejects a non-object.
    let message = decode_error(r#"{"id":"1","method":"ping","params":0}"#);
    assert!(message.contains("invalid type: integer `0`"), "{message}");
}

#[tokio::test]
async fn fake_server_words_the_errors_like_serde() {
    let fake = FakeHerdr::start().await.unwrap();
    let client = fake.client();

    let error = client.call_raw(PROBE_METHOD, json!({})).await.unwrap_err();
    let Error::Api(api) = &error else {
        panic!("expected an api error, got {error:?}");
    };
    assert_eq!(api.code, ErrorCode::InvalidRequest);
    assert!(
        api.message.starts_with(&format!(
            "invalid request: unknown variant `{PROBE_METHOD}`, expected one of `ping`, `server.stop`, "
        )),
        "{}",
        api.message
    );
    assert!(
        api.message.contains(" at line 1 column "),
        "{}",
        api.message
    );
    assert!(error.is_unsupported_method());

    let error = client.call_raw("tab.move", json!(0)).await.unwrap_err();
    let Error::Api(api) = &error else {
        panic!("expected an api error, got {error:?}");
    };
    assert_eq!(api.code, ErrorCode::InvalidRequest);
    assert!(
        api.message
            .starts_with("invalid request: invalid type: integer `0`"),
        "{}",
        api.message
    );
    assert!(
        api.message.contains(" at line 1 column "),
        "{}",
        api.message
    );
    assert!(!error.is_unsupported_method());
    // Nothing was dispatched: the model still has its single tab.
    assert_eq!(
        fake.with_model(|model| model.tab_order("w1")),
        vec!["w1:t1"]
    );
}

// herdr's `Subscription` is an internally tagged enum inside the params of
// `events.subscribe` (`src/api/schema/events.rs:12-18`).
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
#[allow(dead_code)]
enum SubscriptionShape {
    #[serde(rename = "pane.created")]
    PaneCreated {},
    #[serde(rename = "tab.created")]
    TabCreated {},
    #[serde(rename = "pane.scroll_changed")]
    PaneScrollChanged { pane_id: String },
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct SubscribeParams {
    subscriptions: Vec<SubscriptionShape>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "method", content = "params")]
#[allow(dead_code)]
enum SubscribeMethod {
    #[serde(rename = "events.subscribe")]
    EventsSubscribe(SubscribeParams),
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct SubscribeRequest {
    id: String,
    #[serde(flatten)]
    method: SubscribeMethod,
}

fn subscribe_line(entry: serde_json::Value) -> String {
    json!({ "id": "1", "method": "events.subscribe", "params": { "subscriptions": [entry] } })
        .to_string()
}

fn subscribe_error(line: &str) -> String {
    serde_json::from_str::<SubscribeRequest>(line)
        .unwrap_err()
        .to_string()
}

#[test]
fn an_unknown_subscription_type_is_answered_with_the_list_of_types() {
    let line = subscribe_line(json!({ "type": "pane.teleported" }));
    assert_eq!(
        subscribe_error(&line),
        format!(
            "unknown variant `pane.teleported`, expected one of `pane.created`, `tab.created`, `pane.scroll_changed` at line 1 column {}",
            line.len()
        )
    );
    let line = subscribe_line(json!({ "type": "pane.scroll_changed" }));
    assert_eq!(
        subscribe_error(&line),
        format!("missing field `pane_id` at line 1 column {}", line.len())
    );
    let line = subscribe_line(json!({ "pane_id": "w1:p1" }));
    assert_eq!(
        subscribe_error(&line),
        format!("missing field `type` at line 1 column {}", line.len())
    );
}

#[tokio::test]
async fn fake_server_words_subscription_errors_like_serde() {
    let fake = FakeHerdr::start().await.unwrap();
    let client = fake.client();
    let schema: serde_json::Value = serde_json::from_str(VENDORED_SCHEMA_JSON).unwrap();
    let types: Vec<&str> = schema["schemas"]["request"]["$defs"]["Subscription"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| branch["properties"]["type"]["const"].as_str().unwrap())
        .collect();
    assert_eq!(types.len(), 27);
    let listing = types
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");

    let message = |entry: serde_json::Value| {
        let client = client.clone();
        async move {
            let error = client
                .events_subscribe(vec![Subscription::Custom(entry)])
                .await
                .unwrap_err();
            let Error::Api(api) = error else {
                panic!("expected an api error, got {error:?}");
            };
            assert_eq!(api.code, ErrorCode::InvalidRequest);
            api.message
        }
    };

    // An unknown type: serde's listing of all 27 subscription types, in the
    // form pinned by the test above.
    let unknown = message(json!({ "type": "pane.teleported" })).await;
    let (text, column) = unknown.rsplit_once(" at line 1 column ").unwrap();
    assert_eq!(
        text,
        format!("invalid request: unknown variant `pane.teleported`, expected one of {listing}")
    );
    assert!(column.parse::<usize>().is_ok(), "{unknown}");
    // The method exists; it is the entry that is unknown.
    assert!(!unknown.contains("unknown variant `events.subscribe`"));

    let missing = message(json!({ "type": "pane.scroll_changed" })).await;
    assert!(
        missing.starts_with("invalid request: missing field `pane_id` at line 1 column "),
        "{missing}"
    );
    let untyped = message(json!({ "pane_id": "w1:p1" })).await;
    assert!(
        untyped.starts_with("invalid request: missing field `type` at line 1 column "),
        "{untyped}"
    );
    assert_eq!(fake.subscriber_count(), 0);
}

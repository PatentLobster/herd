//! Capability probing: what the client learns about a server, and how it
//! degrades when a method is missing.

use herdr_client::fake::{FakeHerdr, Reply, UnknownMethodStyle};
use herdr_client::*;
use serde_json::json;

async fn start() -> (FakeHerdr, Client) {
    let fake = FakeHerdr::start().await.expect("fake server");
    let client = fake.client();
    (fake, client)
}

#[tokio::test]
async fn a_current_server_supports_every_method() {
    let (fake, client) = start().await;
    let capabilities = client.probe().await.unwrap();
    assert_eq!(capabilities.version, "0.9.5");
    assert_eq!(capabilities.protocol, 22);
    assert!(capabilities.server.as_ref().unwrap().health_check);
    assert_eq!(capabilities.source, ProbeSource::MethodListing);
    for method in Method::ALL {
        assert_eq!(
            capabilities.support(*method),
            Support::Supported,
            "{method}"
        );
        assert!(capabilities.supports(*method));
    }
    assert!(capabilities.unsupported().is_empty());
    assert!(capabilities.unknown().is_empty());
    assert_eq!(capabilities.methods().count(), Method::ALL.len());

    // The listing is the server's whole method list, not only this client's.
    let listed = capabilities.server_methods.as_ref().unwrap();
    assert_eq!(*listed, fake.methods());
    assert_eq!(listed.len(), 102);
    assert_eq!(capabilities.server_has("worktree.list"), Some(true));
    assert_eq!(capabilities.server_has("pane.teleport"), Some(false));

    // Two requests, both without side effects.
    assert_eq!(fake.request_methods(), ["ping", PROBE_METHOD]);
    assert_eq!(fake.requests()[1].params, json!({}));
}

#[tokio::test]
async fn an_older_server_is_degraded_per_method() {
    let (fake, client) = start().await;
    for method in ["tab.move", "layout.set_split_ratio", "notification.show"] {
        fake.remove_method(method);
    }
    let capabilities = client.probe().await.unwrap();
    assert_eq!(capabilities.source, ProbeSource::MethodListing);
    assert_eq!(
        capabilities.unsupported(),
        [
            Method::TabMove,
            Method::LayoutSetSplitRatio,
            Method::NotificationShow
        ]
    );
    assert!(!capabilities.supports(Method::TabMove));
    assert_eq!(capabilities.support(Method::TabMove), Support::Unsupported);
    // Everything else keeps working.
    assert!(capabilities.supports(Method::AgentList));
    assert!(capabilities.supports(Method::PaneMove));
    assert!(capabilities.unknown().is_empty());
    assert_eq!(capabilities.server_has("tab.move"), Some(false));

    // Calling a missing method anyway gives an error the caller can tell
    // apart from a real failure.
    let error = client.tab_move("w1:t1", 0).await.unwrap_err();
    assert!(error.is_unsupported_method(), "{error:?}");
    assert_eq!(error.code(), Some(&ErrorCode::InvalidRequest));
    let error = client.tab_move("w1:t404", 0).await.unwrap_err();
    assert!(error.is_unsupported_method());
    // A supported method that fails is not "unsupported".
    let error = client.pane_get("w1:p404").await.unwrap_err();
    assert!(!error.is_unsupported_method());

    // After an upgrade the next probe sees the method.
    fake.restore_method("tab.move");
    let capabilities = client.probe().await.unwrap();
    assert!(capabilities.supports(Method::TabMove));
    assert_eq!(
        capabilities.unsupported(),
        [Method::LayoutSetSplitRatio, Method::NotificationShow]
    );
}

const FALLBACK: ProbeOptions = ProbeOptions {
    per_method_fallback: true,
};

fn mutating_methods() -> Vec<Method> {
    Method::ALL
        .iter()
        .copied()
        .filter(|method| method.is_mutating())
        .collect()
}

fn read_only_methods() -> Vec<Method> {
    Method::ALL
        .iter()
        .copied()
        .filter(|method| !method.is_mutating())
        .collect()
}

/// No request the fake received names a method that changes state.
fn assert_no_mutating_request(fake: &FakeHerdr) {
    for request in fake.requests() {
        let method = Method::from_wire(&request.method);
        assert!(
            !method.is_some_and(Method::is_mutating),
            "the probe sent {} with params {}",
            request.method,
            request.params
        );
    }
}

#[tokio::test]
async fn the_default_probe_sends_two_harmless_requests() {
    // Whatever the server answers, `probe()` sends `ping` and one made-up
    // method name. It never names a method that changes state.
    assert!(!ProbeOptions::default().per_method_fallback);
    for style in [
        UnknownMethodStyle::SerdeListing,
        UnknownMethodStyle::UnknownMethodCode,
        UnknownMethodStyle::Opaque,
    ] {
        let (fake, client) = start().await;
        fake.set_unknown_method_style(style);
        let capabilities = client.probe().await.unwrap();
        assert_eq!(fake.request_methods(), ["ping", PROBE_METHOD], "{style:?}");
        assert_no_mutating_request(&fake);
        if style != UnknownMethodStyle::SerdeListing {
            // No listing: only `ping` is known, the rest degrades on first use.
            assert_eq!(capabilities.source, ProbeSource::PingOnly);
            assert_eq!(capabilities.unknown().len(), Method::ALL.len() - 1);
            assert!(capabilities.unsupported().is_empty());
            assert!(capabilities.supports(Method::Ping));
        }
    }
}

#[tokio::test]
async fn the_fallback_probes_read_only_methods_and_no_others() {
    let (fake, client) = start().await;
    fake.set_unknown_method_style(UnknownMethodStyle::UnknownMethodCode);
    for method in ["pane.read", "layout.export", "pane.move", "agent.start"] {
        fake.remove_method(method);
    }

    let capabilities = client.probe_with(FALLBACK).await.unwrap();
    assert_eq!(capabilities.source, ProbeSource::PerMethod);
    assert_eq!(capabilities.server_methods, None);
    assert_eq!(capabilities.server_has("pane.move"), None);
    // Read-only methods are decided ...
    assert_eq!(
        capabilities.unsupported(),
        [Method::PaneRead, Method::LayoutExport]
    );
    assert!(capabilities.supports(Method::Ping));
    assert!(capabilities.supports(Method::AgentList));
    assert!(capabilities.supports(Method::SessionSnapshot));
    assert!(capabilities.supports(Method::EventsSubscribe));
    // ... mutating ones are not asked about, missing or not.
    assert_eq!(capabilities.unknown(), mutating_methods());
    assert_eq!(capabilities.support(Method::PaneMove), Support::Unknown);
    assert_eq!(capabilities.support(Method::TabClose), Support::Unknown);

    // What was sent: the two references and every read-only method, each
    // with params that cannot decode. No mutating method was named.
    let requests = fake.requests();
    let probes: Vec<&str> = requests
        .iter()
        .filter(|request| request.params == json!(0))
        .map(|request| request.method.as_str())
        .collect();
    let mut expected = vec![PROBE_METHOD];
    expected.extend(read_only_methods().iter().map(|method| method.as_str()));
    assert_eq!(probes, expected);
    assert_no_mutating_request(&fake);
    let snapshot = fake.with_model(|model| model.snapshot());
    assert_eq!(
        (
            snapshot.tabs.len(),
            snapshot.panes.len(),
            snapshot.agents.len()
        ),
        (1, 1, 0)
    );

    // A mutating method the server lacks shows on first use.
    let error = client
        .pane_move(&PaneMoveParams {
            pane_id: "w1:p1".into(),
            destination: PaneMoveDestination::NewTab {
                workspace_id: None,
                label: None,
            },
            focus: false,
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::UnknownMethod));
    assert!(error.is_unsupported_method());
}

#[tokio::test]
async fn opaque_errors_still_tell_unknown_methods_from_bad_params() {
    let (fake, client) = start().await;
    fake.set_unknown_method_style(UnknownMethodStyle::Opaque);
    fake.remove_method("pane.read");
    let capabilities = client.probe_with(FALLBACK).await.unwrap();
    assert_eq!(capabilities.source, ProbeSource::PerMethod);
    assert_eq!(capabilities.unsupported(), [Method::PaneRead]);
    assert!(capabilities.supports(Method::PaneLayout));
    assert_eq!(capabilities.support(Method::PaneSwap), Support::Unknown);
    assert_no_mutating_request(&fake);
}

#[tokio::test]
async fn a_server_that_gives_nothing_away_leaves_methods_unknown() {
    let (fake, client) = start().await;
    fake.set_unknown_method_style(UnknownMethodStyle::Opaque);
    // This server rejects bad params with the same words as an unknown
    // method. The first `ping` is the real one, the second the reference
    // request with undecodable params.
    fake.script(
        "ping",
        Reply::Result(json!({ "type": "pong", "version": "9.9.9", "protocol": 99 })),
    );
    fake.script("ping", Reply::error("invalid_request", "invalid request"));

    let capabilities = client.probe_with(FALLBACK).await.unwrap();
    assert_eq!(capabilities.version, "9.9.9");
    assert_eq!(capabilities.source, ProbeSource::PingOnly);
    assert!(capabilities.supports(Method::Ping));
    assert_eq!(capabilities.unknown().len(), Method::ALL.len() - 1);
    assert!(capabilities.unsupported().is_empty());
    // `supports` is conservative: unknown is not supported.
    assert!(!capabilities.supports(Method::TabMove));
    assert_eq!(capabilities.support(Method::TabMove), Support::Unknown);
    // The two references only: nothing was probed per method.
    assert_eq!(
        fake.request_methods(),
        ["ping", PROBE_METHOD, PROBE_METHOD, "ping"]
    );
}

#[tokio::test]
async fn a_server_that_runs_undecodable_requests_is_never_handed_a_mutating_one() {
    // The reason mutating methods are not probed: a server that words its
    // errors differently may also treat bad params as "all defaults" and run
    // the method. `tab.create` and `pane.swap` have only optional params.
    let (fake, client) = start().await;
    fake.set_unknown_method_style(UnknownMethodStyle::UnknownMethodCode);
    for method in read_only_methods() {
        if method == Method::Ping {
            continue;
        }
        // This server answers every read-only probe with a success.
        fake.script(method.as_str(), Reply::Result(json!({ "type": "ok" })));
    }
    let capabilities = client.probe_with(FALLBACK).await.unwrap();
    assert_eq!(capabilities.source, ProbeSource::PerMethod);
    assert!(capabilities.unsupported().is_empty());
    assert_eq!(capabilities.unknown(), mutating_methods());
    assert_no_mutating_request(&fake);
    assert_eq!(fake.with_model(|model| model.tab_order("w1")).len(), 1);
}

#[tokio::test]
async fn the_version_and_protocol_number_do_not_gate_anything() {
    let (fake, client) = start().await;
    // A much newer herdr: different version, different binary protocol, an
    // extra method. The client takes it as it is.
    fake.with_model(|model| {
        model.version = "2.0.0-preview.3".into();
        model.protocol = 57;
        model.capabilities = None;
    });
    let capabilities = client.probe().await.unwrap();
    assert_eq!(capabilities.version, "2.0.0-preview.3");
    assert_eq!(capabilities.protocol, 57);
    assert_eq!(capabilities.server, None);
    assert!(capabilities.unsupported().is_empty());
    assert_eq!(client.agent_list().await.unwrap().len(), 0);
}

#[tokio::test]
async fn probing_needs_a_server() {
    let (mut fake, client) = start().await;
    fake.stop().await;
    let error = client.probe().await.unwrap_err();
    assert!(matches!(error, Error::Connect { .. }));
}

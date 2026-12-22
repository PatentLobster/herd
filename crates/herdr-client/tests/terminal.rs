//! Terminal streams against the fake: what an observer and a controller see, and herdr's
//! one-controller rule.

use std::time::Duration;

use herdr_client::fake::FakeHerdr;
use herdr_client::*;

const SIZE: TerminalSize = TerminalSize { cols: 40, rows: 5 };

async fn start() -> (FakeHerdr, Client, String) {
    let fake = FakeHerdr::start().await.expect("fake server");
    let pane = fake.with_model(|m| {
        let ws = m.add_workspace("work");
        let (_, pane) = m.add_tab(&ws, None).expect("a tab");
        m.set_screen(&pane, "one\ntwo\nthree\n");
        pane
    });
    let client = fake.client();
    (fake, client, pane)
}

async fn frame(s: &mut TerminalStream) -> TerminalFrame {
    match tokio::time::timeout(Duration::from_secs(5), s.next()).await {
        Ok(Ok(TerminalEvent::Frame(f))) => f,
        other => panic!("not a frame: {other:?}"),
    }
}

async fn closed(s: &mut TerminalStream) -> Option<String> {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), s.next()).await {
            Ok(Ok(TerminalEvent::Closed(why))) => return why,
            Ok(Ok(TerminalEvent::Frame(_))) => continue,
            other => panic!("not the end: {other:?}"),
        }
    }
}

async fn wait_for(mut ok: impl FnMut() -> bool) {
    for _ in 0..500 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out");
}

#[tokio::test]
async fn an_observer_gets_the_screen_then_each_change() {
    let (fake, client, pane) = start().await;
    assert_eq!(
        client.terminal_socket_path(),
        fake.terminal_socket_path().to_path_buf()
    );
    let mut s = client.terminal_observe(&pane, SIZE).await.unwrap();
    let f = frame(&mut s).await;
    assert_eq!((f.seq, f.cols, f.rows, f.full), (1, 40, 5, true));
    let text = String::from_utf8(f.bytes).unwrap();
    assert!(text.contains("one\r\ntwo\r\nthree"), "{text:?}");

    fake.with_model(|m| m.set_screen(&pane, "four\n"));
    let f = frame(&mut s).await;
    assert!(f.full && String::from_utf8_lossy(&f.bytes).contains("four"));

    // A test's own bytes go out as they are, as one frame that redraws part of the screen.
    assert_eq!(fake.terminal_bytes(&pane, b"\x1b[1;1H<b>x</b>"), 1);
    let f = frame(&mut s).await;
    assert_eq!(
        (f.full, f.bytes.as_slice()),
        (false, &b"\x1b[1;1H<b>x</b>"[..])
    );

    let log = fake.requests();
    let last = log.last().unwrap();
    assert_eq!(
        (last.id.as_str(), last.method.as_str()),
        ("terminal", "terminal.session.observe")
    );
    assert_eq!(last.params["target"], pane.as_str());
    assert_eq!(
        (last.params["cols"].as_u64(), last.params["rows"].as_u64()),
        (Some(40), Some(5))
    );

    fake.close_terminals(&pane, "terminal closed");
    assert_eq!(closed(&mut s).await.as_deref(), Some("terminal closed"));
    assert_eq!(s.next().await.unwrap(), TerminalEvent::Closed(None));
}

#[tokio::test]
async fn an_unknown_target_ends_the_stream_with_herdrs_reason() {
    let (_fake, client, _) = start().await;
    let mut s = client.terminal_observe("w9:p9", SIZE).await.unwrap();
    assert_eq!(
        closed(&mut s).await.as_deref(),
        Some("terminal session observe failed: terminal target w9:p9 not found")
    );
}

/// herdr refuses a client of another protocol version at the hello, with its words.
#[tokio::test]
async fn another_protocol_version_is_refused_at_the_hello() {
    let (fake, client, pane) = start().await;
    fake.set_terminal_version(23);
    let e = client.terminal_observe(&pane, SIZE).await.unwrap_err();
    match e {
        Error::TerminalRefused { method, reason } => {
            assert_eq!(method, "terminal.session.observe");
            assert!(
                reason.contains("client version 22 is older than server version 23"),
                "{reason}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn one_controller_at_a_time_and_a_takeover_ends_the_first() {
    let (fake, client, pane) = start().await;
    let mut watch = client.terminal_observe(&pane, SIZE).await.unwrap();
    frame(&mut watch).await;

    let (mut first, mut keys) = client
        .terminal_control(&pane, SIZE, false)
        .await
        .unwrap()
        .into_split();
    frame(&mut first).await;
    wait_for(|| fake.terminal_clients(&pane) == (1, 1)).await;

    // A second controller without takeover is refused; the first keeps the terminal.
    let mut second = client.terminal_control(&pane, SIZE, false).await.unwrap();
    let why = closed(&mut second.stream).await.unwrap();
    assert!(
        why.contains("already has an attached client; retry with --takeover"),
        "{why}"
    );

    // What the controller types reaches the pane, and every stream sees the screen change.
    keys.send(b"ls\r").await.unwrap();
    wait_for(|| fake.with_model(|m| m.typed(&pane) == Some(&b"ls\r"[..]))).await;
    let f = frame(&mut watch).await;
    assert!(String::from_utf8_lossy(&f.bytes).contains("ls"));

    // A takeover replaces the first controller, which hears why.
    let (mut third, keys3) = client
        .terminal_control(&pane, SIZE, true)
        .await
        .unwrap()
        .into_split();
    assert_eq!(
        closed(&mut first).await.as_deref(),
        Some("terminal attach taken over")
    );
    frame(&mut third).await;
    drop(keys);

    // Letting go ends the controller's stream with `detached`; the observer stays.
    keys3.release().await.unwrap();
    assert_eq!(closed(&mut third).await.as_deref(), Some("detached"));
    wait_for(|| fake.terminal_clients(&pane) == (1, 0)).await;
}

/// A controller whose connection goes away lets go: the next one needs no takeover.
#[tokio::test]
async fn a_controller_that_goes_away_lets_go() {
    let (fake, client, pane) = start().await;
    let c = client.terminal_control(&pane, SIZE, false).await.unwrap();
    wait_for(|| fake.terminal_clients(&pane) == (0, 1)).await;
    drop(c);
    wait_for(|| fake.terminal_clients(&pane) == (0, 0)).await;
    // The next controller needs no takeover.
    let mut c = client.terminal_control(&pane, SIZE, false).await.unwrap();
    frame(&mut c.stream).await;
}

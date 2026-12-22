//! The board's live view of a session (wire.md section 11, "Terminal views"): on the fake
//! herdr with herdd in process. The board watches a planner's pane through herdr's observe
//! stream, and herdd hands herdr's bytes on as they are. The keyboard is the owner's only
//! while they hold the session: take over, type, and a hand back from anywhere ends it, as do
//! closing the view and another controller taking the terminal. Only the signed-in board
//! opens a view: not herdd's socket, not a request without the cookie.

mod common;

use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use herd_protocol::{Request, Response};
use herd_testkit::{http_request, SseEvent, WebOwner};
use herdr_client::TerminalSize;
use serde_json::{json, Value};
use tokio::sync::mpsc;

const T: Duration = Duration::from_secs(20);

/// An open view: its events as they come, read on a thread of their own.
struct View {
    status: u16,
    events: mpsc::UnboundedReceiver<SseEvent>,
    connection: Option<TcpStream>,
}

impl View {
    async fn open(owner: Arc<WebOwner>, session: &str) -> View {
        let path = format!("/api/term/{session}");
        let (tx, events) = mpsc::unbounded_channel();
        let (status, connection) = tokio::task::spawn_blocking(move || {
            let mut s = owner.sse_at(&path, &[]);
            let opened = (s.status, s.connection());
            std::thread::spawn(move || {
                while let Some(e) = s.next_event() {
                    if tx.send(e).is_err() {
                        break;
                    }
                }
            });
            opened
        })
        .await
        .unwrap();
        View {
            status,
            events,
            connection,
        }
    }

    /// The next event of `kind`, past any other; a `closed` on the way fails the test.
    async fn next(&mut self, kind: &str) -> Value {
        let wait = async {
            loop {
                let e = self
                    .events
                    .recv()
                    .await
                    .unwrap_or_else(|| panic!("the view ended before a {kind}"));
                let data = e.json().unwrap_or(Value::Null);
                match e.event.as_deref() {
                    Some(k) if k == kind => return data,
                    Some("closed") => panic!("the view closed before a {kind}: {data}"),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(T, wait)
            .await
            .unwrap_or_else(|_| panic!("no {kind} in the view"))
    }

    /// The next frame whose bytes contain `text`.
    async fn frame_with(&mut self, text: &str) -> Value {
        loop {
            let f = self.next("frame").await;
            if String::from_utf8_lossy(&unbase64(f["data"].as_str().unwrap())).contains(text) {
                return f;
            }
        }
    }

    /// The board goes away: the browser closes the view's connection.
    fn close(&mut self) {
        if let Some(c) = self.connection.take() {
            let _ = c.shutdown(Shutdown::Both);
        }
    }
}

fn unbase64(s: &str) -> Vec<u8> {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes().filter(|c| *c != b'=') {
        let v = A.iter().position(|a| *a == c).expect("base64") as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// `cmd.submit` by the owner on the web; the command's status.
async fn owner_submit(r: &mut Rig, id: &str, kind: &str, params: Value) -> String {
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": kind, "params": params}),
        )
        .await;
    v["result"]["command"]["status"]
        .as_str()
        .unwrap_or_else(|| panic!("{kind}: {v}"))
        .to_string()
}

/// The `reason` detail of an error answer.
fn reason(v: &Value) -> &str {
    v["error"]["detail"]["reason"]
        .as_str()
        .unwrap_or_else(|| panic!("not an error with a reason: {v}"))
}

/// The pane's controllers on the fake.
fn controllers(r: &Rig, pane: &str) -> usize {
    r.fake.terminal_clients(pane).1
}

/// A started rig; `session.start` is at `click`.
async fn rig() -> Rig {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
    })
    .await;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a55_the_board_watches_a_session_and_types_into_it_while_the_owner_holds_it() {
    let mut r = rig().await;
    let (planner, pane) = r.planner().await;
    let owner = r.owner().await;

    // The view: hello, then herdr's whole screen.
    let mut view = View::open(owner.clone(), &planner).await;
    assert_eq!(view.status, 200);
    let hello = view.next("hello").await;
    assert_eq!(hello["session"], planner.as_str(), "{hello}");
    assert_eq!(hello["pane"], pane.as_str(), "{hello}");
    let id = hello["view"].as_str().unwrap().to_string();
    let first = view.next("frame").await;
    assert_eq!(first["full"], true, "{first}");
    assert_eq!(first["cols"], hello["cols"], "{first}");
    let asked = r.requests("terminal.session.observe");
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].params["target"], pane.as_str());

    // herdr's bytes go on as herdr sent them: markup and escape sequences are the board's
    // emulator's to draw, never herdd's to read.
    let hostile = b"\x1b[2;1H<img src=x onerror=alert(1)>\x1b]0;owned\x07\x1b]8;;javascript:alert(1)\x07link\x1b]8;;\x07";
    assert_eq!(r.fake.terminal_bytes(&pane, hostile), 1);
    let f = view.frame_with("onerror").await;
    assert_eq!(unbase64(f["data"].as_str().unwrap()), hostile.to_vec());

    // No keyboard before the owner holds the session.
    let v = r.rpc("term.control", json!({"view": id})).await;
    assert_eq!(reason(&v), "not_held", "{v}");
    let v = r.rpc("term.input", json!({"view": id, "text": "x"})).await;
    assert_eq!(reason(&v), "no_control", "{v}");
    assert_eq!(controllers(&r, &pane), 0);

    // Take over, then the keyboard: herdr's controller, with takeover, and the keys reach the
    // pane as typed.
    let s = owner_submit(
        &mut r,
        "c_a55takeover00000001",
        "session.take_over",
        json!({"session": planner, "reason": "typing by hand"}),
    )
    .await;
    assert_eq!(s, "done");
    let v = r.rpc("term.control", json!({"view": id})).await;
    assert_eq!(v["result"]["control"], true, "{v}");
    assert_eq!(view.next("control").await["control"], true);
    assert_eq!(controllers(&r, &pane), 1);
    let ctl = r.requests("terminal.session.control");
    assert_eq!(ctl.len(), 1, "{ctl:?}");
    assert_eq!(ctl[0].params["target"], pane.as_str());
    assert_eq!(ctl[0].params["takeover"], true);
    let v = r
        .rpc("term.input", json!({"view": id, "text": "ls -la\r\x1b[A"}))
        .await;
    assert!(v.get("result").is_some(), "{v}");
    r.until("the keys reach the pane", T, || async {
        r.fake
            .with_model(|m| m.typed(&pane).map(<[u8]>::to_vec))
            .unwrap_or_default()
            == b"ls -la\r\x1b[A"
    })
    .await;
    view.frame_with("ls -la").await;
    // Nothing typed is kept: not in an event, not in a command.
    let events = format!("{:?}", r.events().await);
    assert!(!events.contains("ls -la"), "a keystroke in the log");

    // A hand back ends the keyboard, within a second or so.
    let s = owner_submit(
        &mut r,
        "c_a55handback00000001",
        "session.hand_back",
        json!({"session": planner}),
    )
    .await;
    assert_eq!(s, "done");
    let off = view.next("control").await;
    assert_eq!(off["control"], false, "{off}");
    r.until("herdr's controller let go", T, || async {
        controllers(&r, &pane) == 0
    })
    .await;
    let v = r.rpc("term.input", json!({"view": id, "text": "y"})).await;
    assert_eq!(reason(&v), "no_control", "{v}");
    let v = r.rpc("term.control", json!({"view": id})).await;
    assert_eq!(reason(&v), "not_held", "{v}");

    // Another controller takes the terminal: the view's keyboard ends with herdr's words.
    let s = owner_submit(
        &mut r,
        "c_a55takeover00000002",
        "session.take_over",
        json!({"session": planner}),
    )
    .await;
    assert_eq!(s, "done");
    let v = r.rpc("term.control", json!({"view": id})).await;
    assert_eq!(v["result"]["control"], true, "{v}");
    assert_eq!(view.next("control").await["control"], true);
    let other = r
        .fake
        .client()
        .terminal_control(&pane, TerminalSize { cols: 80, rows: 24 }, true)
        .await
        .expect("a second controller");
    let off = view.next("control").await;
    assert_eq!(off["control"], false, "{off}");
    assert!(
        off["reason"].as_str().unwrap().contains("taken over"),
        "{off}"
    );
    drop(other);
    r.until("the other controller let go", T, || async {
        controllers(&r, &pane) == 0
    })
    .await;

    // Closing the view lets go of the keyboard and of the observer.
    let v = r.rpc("term.control", json!({"view": id})).await;
    assert_eq!(v["result"]["control"], true, "{v}");
    r.until("the keyboard again", T, || async {
        controllers(&r, &pane) == 1
    })
    .await;
    view.close();
    r.until("the view's streams let go", T, || async {
        r.fake.terminal_clients(&pane) == (0, 0)
    })
    .await;
    let v = r.rpc("term.control", json!({"view": id})).await;
    assert_eq!(reason(&v), "no_view", "{v}");
    let s = owner_submit(
        &mut r,
        "c_a55handback00000002",
        "session.hand_back",
        json!({"session": planner}),
    )
    .await;
    assert_eq!(s, "done");

    // Only herd's own sessions: no view of a pane herd did not start, and herdr is not asked.
    let mut none = View::open(owner.clone(), "s_notasessionatall00").await;
    let closed = none.next("closed").await;
    assert!(
        closed["reason"]
            .as_str()
            .unwrap()
            .contains("herd shows only"),
        "{closed}"
    );
    let shell = r.first_pane();
    assert!(r
        .requests("terminal.session.observe")
        .iter()
        .chain(r.requests("terminal.session.control").iter())
        .all(|q| q.params["target"] == pane.as_str() && q.params["target"] != shell.as_str()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a55_only_the_signed_in_board_opens_a_view() {
    let mut r = rig().await;
    let (planner, _pane) = r.planner().await;
    let owner = r.owner().await;
    let web = r.d().web_addr();
    let path = format!("/api/term/{planner}");
    let cookie = owner.cookie().to_string();
    let answers = tokio::task::spawn_blocking(move || {
        let get = |addr: std::net::SocketAddr, headers: &[(&str, &str)]| {
            http_request(addr, "GET", &path, headers, b"")
                .unwrap()
                .status
        };
        let web_host = web.to_string();
        (
            // No cookie, and a cookie on another host.
            get(web, &[("Host", web_host.as_str())]),
            get(web, &[("Host", "example.org"), ("Cookie", cookie.as_str())]),
        )
    })
    .await
    .unwrap();
    assert_eq!(answers.0, 401, "no cookie");
    assert_ne!(answers.1, 200, "another host");
    assert!(r.requests("terminal.session.observe").is_empty());

    // The keyboard is the web app's: herdd's socket refuses it.
    let socket = r.home.home.socket();
    let answer = tokio::task::spawn_blocking(move || {
        let req = Request::new(
            "a55",
            "term.control",
            json!({"view": "0123"}).as_object().unwrap().clone(),
        );
        herd::client::call(&socket, &req, Duration::from_secs(10)).unwrap()
    })
    .await
    .unwrap();
    match answer {
        Response::Err { error, .. } => {
            assert_eq!(error.code.as_str(), "bad_request", "{error:?}");
        }
        other => panic!("the socket typed: {other:?}"),
    }
    // And the web without the write token: a write needs it.
    let headers = owner.headers(false);
    let addr = owner.addr();
    let status = tokio::task::spawn_blocking(move || {
        let mut h: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        h.push(("Content-Type", "application/json"));
        let body = json!({"id": "w1", "method": "term.control", "params": {"view": "0123"}});
        http_request(addr, "POST", "/api/rpc", &h, body.to_string().as_bytes())
            .unwrap()
            .status
    })
    .await
    .unwrap();
    assert_ne!(status, 200, "a write without the token");
}

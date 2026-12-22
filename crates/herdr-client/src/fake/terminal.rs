//! The fake's terminal streams: herdr's client socket for `terminal session observe` and
//! `terminal session control` ([`crate::terminal`]).
//!
//! As herdr 0.9.5 does: the hello must carry the fake's protocol version (herdr's own by
//! default) or the welcome refuses it with herdr's words; a target is a pane id or a terminal
//! id, and an unknown one ends the stream at once; any number of observers, one controller per
//! terminal, a second refused unless it takes over, and the one it replaces told
//! `terminal attach taken over`; `Detach` ends with `detached`.
//!
//! The picture is the model's screen text: a full frame when a stream opens and whenever the
//! text changes (looked at every 10 ms), each the last lines that fit, cut to the width asked
//! for. A test can send any bytes as a frame with [`FakeHerdr::terminal_bytes`]. A
//! controller's input goes to [`Model::typed`] and is echoed on the screen. Every stream is
//! logged in the request log as `terminal.session.observe` or `terminal.session.control`, with
//! id `terminal` and params `target`, `takeover`, `cols` and `rows`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use super::{FakeHerdr, RecordedRequest, Shared};
use crate::terminal::{
    put_bytes, put_opt_str, put_uint, read_message, write_message, Reader, CONTROL, OBSERVE,
    PROTOCOL_VERSION,
};

/// One open terminal stream.
pub(super) struct TermConn {
    id: u64,
    pane: String,
    control: bool,
    tx: mpsc::UnboundedSender<TermPush>,
}

/// What the fake sends a stream besides the screen.
pub(super) enum TermPush {
    Bytes(Vec<u8>),
    Shutdown(String),
}

/// The fake's terminal state, inside its lock.
#[derive(Default)]
pub(super) struct Terminals {
    conns: Vec<TermConn>,
    next: u64,
    /// The protocol version the fake speaks: herdr's when None.
    version: Option<u32>,
}

impl FakeHerdr {
    /// Sends `bytes` as one frame to every stream of `pane`, as herdr's renderer would send
    /// them; answers how many streams got it. The bytes are the test's: markup, escape
    /// sequences, anything.
    pub fn terminal_bytes(&self, pane: &str, bytes: &[u8]) -> usize {
        let state = self.shared.lock();
        state
            .terminals
            .conns
            .iter()
            .filter(|c| c.pane == pane)
            .filter(|c| c.tx.send(TermPush::Bytes(bytes.to_vec())).is_ok())
            .count()
    }

    /// The open streams of `pane`: observers and controllers.
    pub fn terminal_clients(&self, pane: &str) -> (usize, usize) {
        let state = self.shared.lock();
        let of = |control: bool| {
            state
                .terminals
                .conns
                .iter()
                .filter(|c| c.pane == pane && c.control == control && !c.tx.is_closed())
                .count()
        };
        (of(false), of(true))
    }

    /// Ends every stream of `pane` with `reason`, as herdr does when the terminal goes.
    pub fn close_terminals(&self, pane: &str, reason: &str) -> usize {
        let state = self.shared.lock();
        state
            .terminals
            .conns
            .iter()
            .filter(|c| c.pane == pane)
            .filter(|c| c.tx.send(TermPush::Shutdown(reason.to_owned())).is_ok())
            .count()
    }

    /// Speak another client protocol version than herdr 0.9.5's, to imitate another herdr.
    pub fn set_terminal_version(&self, version: u32) {
        self.shared.lock().terminals.version = Some(version);
    }

    /// Ends every terminal stream, as a stopping herdr does.
    pub(super) fn drop_terminals(&self) {
        let mut state = self.shared.lock();
        for c in std::mem::take(&mut state.terminals.conns) {
            let _ =
                c.tx.send(TermPush::Shutdown("server is shutting down".into()));
        }
    }
}

fn welcome(version: u32, error: Option<&str>) -> Vec<u8> {
    let mut m = Vec::new();
    put_uint(&mut m, 0);
    put_uint(&mut m, u64::from(version));
    put_uint(&mut m, 1); // TerminalAnsi
    put_opt_str(&mut m, error);
    m
}

fn shutdown(reason: &str) -> Vec<u8> {
    let mut m = Vec::new();
    put_uint(&mut m, 3);
    put_opt_str(&mut m, Some(reason));
    m
}

fn frame(seq: u64, cols: u16, rows: u16, full: bool, bytes: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(bytes.len() + 16);
    put_uint(&mut m, 1);
    put_uint(&mut m, seq);
    put_uint(&mut m, u64::from(cols));
    put_uint(&mut m, u64::from(rows));
    m.push(u8::from(full));
    put_bytes(&mut m, bytes);
    m
}

/// The screen text as a full redraw: clear, home, the last `rows` lines cut to `cols`.
fn draw(screen: &str, cols: u16, rows: u16) -> Vec<u8> {
    let lines: Vec<&str> = screen.lines().collect();
    let from = lines.len().saturating_sub(usize::from(rows));
    let body: Vec<String> = lines[from..].iter().map(|l| cut(l, cols)).collect();
    let mut out = b"\x1b[?2026h\x1b[2J\x1b[H".to_vec();
    out.extend_from_slice(body.join("\r\n").as_bytes());
    out.extend_from_slice(b"\x1b[?2026l");
    out
}

/// A line cut to `cols` characters that show: escape sequences count nothing.
fn cut(line: &str, cols: u16) -> String {
    let (mut out, mut shown, mut escape) = (String::new(), 0, false);
    for c in line.chars() {
        if escape || c == '\u{1b}' {
            escape = c == '\u{1b}' || c == '[' || !(c.is_ascii_alphabetic() || c == '~');
            out.push(c);
        } else if shown < usize::from(cols) {
            shown += 1;
            out.push(c);
        }
    }
    out
}

enum In {
    Input(Vec<u8>),
    Detach,
    Gone,
}

async fn send(w: &mut OwnedWriteHalf, m: &[u8]) -> bool {
    write_message(w, "fake", m).await.is_ok()
}

pub(super) async fn serve(stream: UnixStream, shared: Arc<Shared>) {
    let (mut read, mut write) = stream.into_split();
    let version = shared.lock().terminals.version.unwrap_or(PROTOCOL_VERSION);
    let Ok(Some(hello)) = read_message(&mut read, "fake").await else {
        return;
    };
    let mut r = Reader::new(&hello);
    let (cols, rows) = match (r.uint(), r.uint(), r.uint(), r.uint()) {
        (Some(0), Some(v), Some(c), Some(h)) => {
            if v != u64::from(version) {
                let why = if v < u64::from(version) {
                    format!("client version {v} is older than server version {version}; please upgrade your herdr client")
                } else {
                    format!("client version {v} is newer than server version {version}; please upgrade the herdr server")
                };
                send(&mut write, &welcome(version, Some(&why))).await;
                return;
            }
            (
                u16::try_from(c).unwrap_or(u16::MAX).max(1),
                u16::try_from(h).unwrap_or(u16::MAX).max(1),
            )
        }
        _ => {
            let why = "expected TerminalHello or ClientShellHello as first message";
            send(&mut write, &welcome(version, Some(why))).await;
            return;
        }
    };
    if !send(&mut write, &welcome(version, None)).await {
        return;
    }
    let Ok(Some(ask)) = read_message(&mut read, "fake").await else {
        return;
    };
    let mut r = Reader::new(&ask);
    let (method, target, takeover) = match r.uint() {
        Some(7) => (OBSERVE, r.string(), false),
        Some(8) => {
            let t = r.string();
            (CONTROL, t, r.bool().unwrap_or(false))
        }
        _ => return,
    };
    let Some(target) = target else { return };
    let control = method == CONTROL;
    let action = if control { "control" } else { "observe" };

    let (tx, mut pushes) = mpsc::unbounded_channel();
    let registered = {
        let mut state = shared.lock();
        let request = RecordedRequest {
            id: "terminal".into(),
            method: method.into(),
            params: json!({"target": target, "takeover": takeover, "cols": cols, "rows": rows}),
        };
        state.requests.push(request);
        state.answers.push(None);
        match state.model.terminal_target(&target) {
            None => Err(format!(
                "terminal session {action} failed: terminal target {target} not found"
            )),
            Some((pane, terminal)) => {
                let held = state
                    .terminals
                    .conns
                    .iter()
                    .position(|c| c.control && c.pane == pane && !c.tx.is_closed());
                match held {
                    Some(_) if control && !takeover => Err(format!(
                        "terminal attach failed: terminal {terminal} already has an attached client; retry with --takeover"
                    )),
                    _ => {
                        if control {
                            if let Some(i) = held {
                                let old = state.terminals.conns.remove(i);
                                let _ = old
                                    .tx
                                    .send(TermPush::Shutdown("terminal attach taken over".into()));
                            }
                        }
                        state.terminals.next += 1;
                        let id = state.terminals.next;
                        state.terminals.conns.push(TermConn {
                            id,
                            pane: pane.clone(),
                            control,
                            tx,
                        });
                        let screen = state.model.screen(&pane).unwrap_or_default().to_owned();
                        Ok((id, pane, screen))
                    }
                }
            }
        }
    };
    let (id, pane, mut last) = match registered {
        Ok(x) => x,
        Err(why) => {
            send(&mut write, &shutdown(&why)).await;
            return;
        }
    };

    // The client's messages, read on a task of their own: a half-read message must not be
    // lost to the select below.
    let (in_tx, mut input) = mpsc::unbounded_channel();
    let reader = tokio::spawn(async move {
        loop {
            let m = match read_message(&mut read, "fake").await {
                Ok(Some(m)) => m,
                _ => {
                    let _ = in_tx.send(In::Gone);
                    return;
                }
            };
            let mut r = Reader::new(&m);
            let msg = match r.uint() {
                Some(1) => r.bytes().map(|b| In::Input(b.to_vec())),
                Some(4) => Some(In::Detach),
                _ => None,
            };
            if let Some(msg) = msg {
                let detach = matches!(msg, In::Detach);
                if in_tx.send(msg).is_err() || detach {
                    return;
                }
            }
        }
    });

    let mut seq = 1;
    let mut ok = send(
        &mut write,
        &frame(seq, cols, rows, true, &draw(&last, cols, rows)),
    )
    .await;
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    while ok {
        tokio::select! {
            push = pushes.recv() => match push {
                Some(TermPush::Bytes(b)) => {
                    seq += 1;
                    ok = send(&mut write, &frame(seq, cols, rows, false, &b)).await;
                }
                Some(TermPush::Shutdown(why)) => {
                    send(&mut write, &shutdown(&why)).await;
                    break;
                }
                None => break,
            },
            msg = input.recv() => match msg {
                Some(In::Input(b)) => {
                    // herdr takes input from the controller only.
                    if control {
                        shared.lock().model.terminal_input(&pane, &b);
                    }
                }
                Some(In::Detach) => {
                    send(&mut write, &shutdown("detached")).await;
                    break;
                }
                Some(In::Gone) | None => break,
            },
            _ = tick.tick() => {
                let now = shared.lock().model.screen(&pane).map(str::to_owned);
                match now {
                    Some(now) if now != last => {
                        last = now;
                        seq += 1;
                        ok = send(&mut write, &frame(seq, cols, rows, true, &draw(&last, cols, rows))).await;
                    }
                    Some(_) => {}
                    None => {
                        send(&mut write, &shutdown("terminal closed")).await;
                        break;
                    }
                }
            }
        }
    }
    reader.abort();
    shared.lock().terminals.conns.retain(|c| c.id != id);
}

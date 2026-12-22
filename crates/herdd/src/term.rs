//! The board's live view of a session's terminal, and the owner's keyboard in it (wire.md
//! section 11, "Terminal views").
//!
//! - `GET /api/term/<session>` is a `text/event-stream` of herdr's `terminal session
//!   observe` of the session's pane: `hello` (the view's id and size), a `frame` per frame of
//!   ANSI bytes, `control` when the keyboard comes or goes, `closed` at the end. Only a live
//!   session herd started and bound in this herdr lifetime is shown, as for `pane.peek`, and
//!   herdr is asked about no other pane. It needs the board's cookie, like `/api/events`.
//! - `term.control`, `term.input` and `term.release` (the owner on the web) give a view
//!   herdr's `terminal session control` of the pane, with takeover, while the owner holds the
//!   session (a take over), type into it, and let it go. A view has the keyboard until it is
//!   released, the view closes, herdr gives the terminal to another controller, or the session
//!   stops being held by the owner (a hand back from anywhere ends it within a second).
//!   Keystrokes are never stored.
//!
//! herdd never draws a frame: it hands herdr's bytes on as they are, in base64, and the board
//! draws them with its terminal emulator, never as markup.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use artifacts::serve::http::Request as HttpRequest;
use herd_protocol::types::{TermControlParams, TermInputParams, TermReleaseParams};
use herd_protocol::{ActorKind, ErrorBody, ErrorCode, GuardMode, SessionState};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::state::{lock, Shared};
use crate::HerdrView;

/// The size, in cells, herdr draws a view at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TermSize {
    /// Columns.
    pub cols: u16,
    /// Rows.
    pub rows: u16,
}

/// One frame of herdr's: ANSI bytes for a terminal of `cols` by `rows`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermFrame {
    /// Counts up from 1 per stream.
    pub seq: u64,
    /// Columns.
    pub cols: u16,
    /// Rows.
    pub rows: u16,
    /// The bytes redraw the whole screen.
    pub full: bool,
    /// The bytes, as herdr sent them.
    pub bytes: Vec<u8>,
}

/// What a terminal stream says next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermEvent {
    /// A frame.
    Frame(TermFrame),
    /// The stream ended, with herdr's reason when it gave one.
    Closed(Option<String>),
}

/// The frames of one stream, in order.
pub type TermRx = mpsc::Receiver<TermEvent>;

/// The keyboard of one pane: its frames, and where its input goes. Dropping `input` lets the
/// pane go.
pub struct TermControl {
    /// The controller's own frames (herdd reads them only for the end).
    pub events: TermRx,
    /// Bytes for the pane, as typed.
    pub input: mpsc::Sender<Vec<u8>>,
}

/// The future of [`crate::ObserverPort::watch`]: the stream, or why there is none.
pub type WatchFuture = Pin<Box<dyn Future<Output = Result<TermRx, String>> + Send>>;
/// The future of [`crate::ObserverPort::control`]: the keyboard, or why there is none.
pub type ControlFuture = Pin<Box<dyn Future<Output = Result<TermControl, String>> + Send>>;

/// A view's size when herdr's layout gives the pane none.
const DEFAULT_SIZE: TermSize = TermSize {
    cols: 120,
    rows: 40,
};
/// The most `term.input` takes at once.
pub const INPUT_MAX: usize = 64 * 1024;
/// How often a view with the keyboard checks that the owner still holds the session.
const HOLD_CHECK: Duration = Duration::from_secs(1);

/// Open views, by id.
#[derive(Default)]
pub(crate) struct Views {
    map: HashMap<String, View>,
}

struct View {
    session: String,
    pane: String,
    size: TermSize,
    notes: mpsc::UnboundedSender<Note>,
    control: Option<Control>,
}

struct Control {
    /// Tells this control from a later one of the same view.
    id: u64,
    input: mpsc::Sender<Vec<u8>>,
    task: JoinHandle<()>,
}

impl Drop for Control {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What a view's stream hears besides frames.
enum Note {
    Control { on: bool, reason: Option<String> },
}

/// The pane of a session the board may watch, and the size to draw it at; or why not.
async fn watchable(shared: &Arc<Shared>, session: &str) -> Result<(String, TermSize), String> {
    let observer = match shared.herdr_view() {
        HerdrView::Connected { .. } => shared.observer().cloned(),
        HerdrView::Off => return Err("herd has no herdr to read panes from.".into()),
        HerdrView::Unreachable => return Err("herdr can't be reached.".into()),
    };
    let Some(observer) = observer else {
        return Err("herdr can't be reached.".into());
    };
    let Some(since) = observer.connected_since() else {
        return Err("herdr can't be reached.".into());
    };
    let terminals = observer.terminals();
    let id = session.to_string();
    let pane = shared
        .store
        .read(move |v| {
            let Some(s) = v.session(&id)? else {
                return Ok(None);
            };
            let this_lifetime = s.bound_at.is_some_and(|b| b >= since)
                || s.terminal_id
                    .as_ref()
                    .is_some_and(|t| terminals.contains(t));
            let ok = s.state == SessionState::Live
                && s.role.is_some()
                && this_lifetime
                && v.bound_by_herd(&s.id)?;
            Ok::<_, herd_store::Error>(if ok { s.pane_id } else { None })
        })
        .await
        .map_err(|e| e.to_string())?;
    let Some(pane) = pane else {
        return Err(
            "herd shows only the panes of live agents it started and bound since herdr connected."
                .into(),
        );
    };
    let size = observer
        .layout()
        .and_then(|l| {
            l.workspaces
                .iter()
                .flat_map(|w| &w.tabs)
                .flat_map(|t| &t.panes)
                .find(|p| p.pane == pane)
                .map(|p| TermSize {
                    cols: u16::try_from(p.w).unwrap_or(u16::MAX),
                    rows: u16::try_from(p.h).unwrap_or(u16::MAX),
                })
        })
        .filter(|s| s.cols > 0 && s.rows > 0)
        .unwrap_or(DEFAULT_SIZE);
    let size = TermSize {
        cols: size.cols.clamp(20, 500),
        rows: size.rows.clamp(5, 200),
    };
    Ok((pane, size))
}

fn event(kind: &str, data: &Value) -> String {
    format!("event: {kind}\ndata: {data}\n\n")
}

/// `GET /api/term/<session>`, after the cookie was checked: the stream until herdr ends it,
/// the board goes away or the web sign-in ends.
pub(crate) async fn stream(
    shared: &Arc<Shared>,
    w1: &[(String, String)],
    req: &HttpRequest,
    session: &str,
    mut stream: TcpStream,
) -> std::io::Result<()> {
    let mut head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n".to_string();
    for (k, v) in w1 {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    let opened = match watchable(shared, session).await {
        Ok((pane, size)) => match shared.observer() {
            Some(o) => o.watch(&pane, size).await.map(|rx| (pane, size, rx)),
            None => Err("herdr can't be reached.".into()),
        },
        Err(why) => Err(why),
    };
    let (pane, size, mut frames) = match opened {
        Ok(x) => x,
        Err(why) => {
            stream
                .write_all(event("closed", &json!({ "reason": why })).as_bytes())
                .await?;
            return stream.shutdown().await;
        }
    };
    let view = shared.random_hex(16);
    let (notes_tx, mut notes) = mpsc::unbounded_channel();
    lock(&shared.views).map.insert(
        view.clone(),
        View {
            session: session.to_string(),
            pane: pane.clone(),
            size,
            notes: notes_tx,
            control: None,
        },
    );
    let r = async {
        let (mut from_board, mut stream) = stream.split();
        let mut ignored = [0u8; 256];
        let hello = json!({
            "view": view, "session": session, "pane": pane,
            "cols": size.cols, "rows": size.rows,
        });
        stream.write_all(event("hello", &hello).as_bytes()).await?;
        loop {
            // The cookie was checked when the view opened; it stops when the sign-in ends.
            if crate::http::session_token(shared, req).is_none() {
                return Ok(());
            }
            tokio::select! {
                // The board sends nothing after its request: the end of it is the view closing.
                n = from_board.read(&mut ignored) => match n {
                    Ok(0) | Err(_) => return Ok(()),
                    Ok(_) => {}
                },
                ev = frames.recv() => match ev {
                    Some(TermEvent::Frame(f)) => {
                        let data = json!({
                            "seq": f.seq, "cols": f.cols, "rows": f.rows, "full": f.full,
                            "data": artifacts::util::base64(&f.bytes),
                        });
                        stream.write_all(event("frame", &data).as_bytes()).await?;
                    }
                    Some(TermEvent::Closed(why)) => {
                        let why = why.unwrap_or_else(|| "herdr ended the stream".into());
                        stream.write_all(event("closed", &json!({ "reason": why })).as_bytes()).await?;
                        return Ok(());
                    }
                    None => {
                        let why = "herdr ended the stream";
                        stream.write_all(event("closed", &json!({ "reason": why })).as_bytes()).await?;
                        return Ok(());
                    }
                },
                note = notes.recv() => match note {
                    Some(Note::Control { on, reason }) => {
                        let data = json!({ "control": on, "reason": reason });
                        stream.write_all(event("control", &data).as_bytes()).await?;
                    }
                    None => return Ok(()),
                },
                _ = tokio::time::sleep(shared.timings.sse_keepalive) => {
                    stream.write_all(herd_protocol::SSE_KEEPALIVE.as_bytes()).await?;
                }
            }
        }
    };
    let result: std::io::Result<()> = r.await;
    // The view goes, and with it its keyboard: herdr's controller is let go.
    lock(&shared.views).map.remove(&view);
    let _ = stream.shutdown().await;
    result
}

fn no_view(view: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::NotFound,
        format!("no open view {view}: open the session's live view again"),
    )
    .detail("reason", "no_view")
}

/// The owner holds `session`: a take over, not herd's own hold of a restored agent.
async fn held_by_owner(shared: &Arc<Shared>, session: &str) -> Result<bool, ErrorBody> {
    let id = session.to_string();
    shared
        .store
        .read(move |v| {
            let live = v
                .session(&id)?
                .is_some_and(|s| s.state == SessionState::Live);
            let held = v
                .guard(&id)?
                .is_some_and(|g| g.mode == GuardMode::Held && g.by.kind != ActorKind::Herdd);
            Ok::<_, herd_store::Error>(live && held)
        })
        .await
        .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))
}

/// Ends a view's keyboard, if it still has the one `id` names, and tells its stream why.
fn end_control(shared: &Shared, view: &str, id: Option<u64>, reason: Option<String>) {
    let mut views = lock(&shared.views);
    let Some(v) = views.map.get_mut(view) else {
        return;
    };
    if id.is_some() && v.control.as_ref().map(|c| c.id) != id {
        return;
    }
    if v.control.take().is_some() {
        let _ = v.notes.send(Note::Control { on: false, reason });
    }
}

/// `term.control`: the view gets herdr's controller of its pane, taking it from whoever had it.
pub(crate) async fn control(
    shared: &Arc<Shared>,
    p: TermControlParams,
) -> Result<Value, ErrorBody> {
    let (session, pane, size, has) = {
        let views = lock(&shared.views);
        let v = views.map.get(&p.view).ok_or_else(|| no_view(&p.view))?;
        (
            v.session.clone(),
            v.pane.clone(),
            v.size,
            v.control.is_some(),
        )
    };
    if has {
        return Ok(json!({ "control": true }));
    }
    if !held_by_owner(shared, &session).await? {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            "take the session over first: the keyboard is yours only while you hold it",
        )
        .detail("reason", "not_held"));
    }
    let Some(observer) = shared.observer().cloned() else {
        return Err(ErrorBody::new(
            ErrorCode::Unavailable,
            "herdr can't be reached",
        ));
    };
    let TermControl { mut events, input } = observer
        .control(&pane, size)
        .await
        .map_err(|why| ErrorBody::new(ErrorCode::Unavailable, why).detail("reason", "herdr"))?;
    let id = u64::from_le_bytes({
        let mut b = [0u8; 8];
        shared.entropy.fill(&mut b);
        b
    });
    // Watches the keyboard: herdr ends it, or the owner stops holding the session.
    let task = {
        let shared = shared.clone();
        let view = p.view.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(HOLD_CHECK);
            let reason = loop {
                tokio::select! {
                    ev = events.recv() => match ev {
                        Some(TermEvent::Frame(_)) => {}
                        Some(TermEvent::Closed(why)) => {
                            break Some(why.unwrap_or_else(|| "herdr ended the keyboard".into()));
                        }
                        None => break Some("herdr ended the keyboard".into()),
                    },
                    _ = tick.tick() => {
                        if !held_by_owner(&shared, &session).await.unwrap_or(false) {
                            break Some("you no longer hold the session".into());
                        }
                    }
                }
            };
            end_control(&shared, &view, Some(id), reason);
        })
    };
    let mut views = lock(&shared.views);
    let Some(v) = views.map.get_mut(&p.view) else {
        task.abort();
        return Err(no_view(&p.view));
    };
    v.control = Some(Control { id, input, task });
    let _ = v.notes.send(Note::Control {
        on: true,
        reason: None,
    });
    Ok(json!({ "control": true }))
}

/// `term.input`: the text goes to the pane, as typed, through the view's keyboard.
pub(crate) async fn input(shared: &Arc<Shared>, p: TermInputParams) -> Result<Value, ErrorBody> {
    if p.text.len() > INPUT_MAX {
        return Err(ErrorBody::bad_param(
            "text",
            format!("at most {INPUT_MAX} bytes at once"),
        ));
    }
    let (session, tx) = {
        let views = lock(&shared.views);
        let v = views.map.get(&p.view).ok_or_else(|| no_view(&p.view))?;
        let c = v.control.as_ref().ok_or_else(|| {
            ErrorBody::new(
                ErrorCode::Precondition,
                "this view doesn't have the keyboard",
            )
            .detail("reason", "no_control")
        })?;
        (v.session.clone(), c.input.clone())
    };
    if !held_by_owner(shared, &session).await? {
        end_control(
            shared,
            &p.view,
            None,
            Some("you no longer hold the session".into()),
        );
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            "you no longer hold the session: take it over again to type",
        )
        .detail("reason", "not_held"));
    }
    if p.text.is_empty() {
        return Ok(json!({}));
    }
    tx.send(p.text.into_bytes()).await.map_err(|_| {
        ErrorBody::new(ErrorCode::Unavailable, "herdr ended the keyboard")
            .detail("reason", "no_control")
    })?;
    Ok(json!({}))
}

/// `term.release`: the view lets go of the keyboard.
pub(crate) async fn release(
    shared: &Arc<Shared>,
    p: TermReleaseParams,
) -> Result<Value, ErrorBody> {
    if !lock(&shared.views).map.contains_key(&p.view) {
        return Err(no_view(&p.view));
    }
    end_control(shared, &p.view, None, Some("you let go".into()));
    Ok(json!({}))
}

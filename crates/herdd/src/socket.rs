//! The Unix socket (wire.md section 1): newline-delimited JSON, responses in request order,
//! `events.follow` streaming.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use herd_protocol::types::{
    EventsFollowParams, FollowLine, FollowStarted, SessionDeliverParams, SessionDeliverResult,
};
use herd_protocol::{
    decode_request, encode_line, methods, ActorKind, Channel, ErrorBody, ErrorCode, Response,
    SessionState, LINE_LIMIT,
};
use herd_store::model::EventQuery;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::dispatch::{self, Transport};
use crate::state::Shared;
use crate::wire::{self, store_error};

/// Binds the socket: a stale file is removed first; the socket is 0600 in a 0700 directory.
pub(crate) fn bind(path: &Path) -> std::io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        crate::sys::mkdir_private(dir)?;
    }
    let _ = std::fs::remove_file(path);
    let l = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(l)
}

pub(crate) async fn serve(shared: Arc<Shared>, listener: UnixListener) {
    let mut backoff = crate::sys::AcceptBackoff::default();
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => {
                backoff.reset();
                stream
            }
            Err(_) => {
                backoff.wait().await;
                continue;
            }
        };
        let s = shared.clone();
        tokio::spawn(async move {
            let _ = connection(s, stream).await;
        });
    }
}

async fn write_resp(w: &mut tokio::net::unix::OwnedWriteHalf, r: &Response) -> std::io::Result<()> {
    let line = encode_line(r).unwrap_or_else(|_| {
        b"{\"id\":\"\",\"error\":{\"code\":\"internal\",\"message\":\"response too long\"}}\n"
            .to_vec()
    });
    w.write_all(&line).await
}

async fn connection(shared: Arc<Shared>, stream: UnixStream) -> std::io::Result<()> {
    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r);
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = (&mut reader)
            .take(LINE_LIMIT as u64 + 1)
            .read_until(b'\n', &mut line)
            .await?;
        if n == 0 {
            return Ok(());
        }
        if line.len() > LINE_LIMIT {
            let r = Response::Err {
                id: String::new(),
                error: ErrorBody::new(ErrorCode::BadRequest, "line longer than 1 MiB"),
            };
            write_resp(&mut w, &r).await?;
            return Ok(());
        }
        let req = match decode_request(&line) {
            Ok(r) => r,
            Err((id, error)) => {
                write_resp(&mut w, &Response::Err { id, error }).await?;
                continue;
            }
        };
        if req.method == methods::EVENTS_FOLLOW {
            return follow(shared, req, reader, w).await;
        }
        if req.method == methods::SESSION_DELIVER {
            return deliver(shared, req, reader, w).await;
        }
        let resp = dispatch::handle(&shared, req, Transport::Socket).await;
        write_resp(&mut w, &resp).await?;
    }
}

async fn follow(
    shared: Arc<Shared>,
    req: herd_protocol::Request,
    mut reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    mut w: tokio::net::unix::OwnedWriteHalf,
) -> std::io::Result<()> {
    let id = req.id.clone();
    let fail = |error: ErrorBody| Response::Err {
        id: id.clone(),
        error,
    };
    if let Some(e) = req.version_error() {
        return write_resp(&mut w, &fail(e)).await;
    }
    let p: EventsFollowParams = match dispatch::params(&req.params) {
        Ok(p) => p,
        Err(e) => return write_resp(&mut w, &fail(e)).await,
    };
    let caller = dispatch::derive(&shared, req.ctx.as_ref(), Channel::Socket).await;
    let filter = dispatch::follow_filter(&caller, p.kinds, p.plan, p.item, p.session, p.inbox);
    let mut cursor =
        match dispatch::stream_start(&shared, p.since.as_deref(), p.consumer.as_deref()).await {
            Ok(c) => c,
            Err(e) => return write_resp(&mut w, &fail(e)).await,
        };
    let started = Response::Ok {
        id: id.clone(),
        result: wire::to_value(&FollowStarted {
            following: true,
            from: cursor.to_string(),
        }),
    };
    write_resp(&mut w, &started).await?;
    let epoch = shared.store.identity().epoch.clone();
    let profile = shared.store.identity().profile.clone();
    let mut sink = Vec::new();
    loop {
        let q = EventQuery::after(cursor.clone())
            .limit(EventQuery::MAX_LIMIT)
            .filter(filter.clone());
        let page = match shared.store.events(q).await {
            Ok(p) => p,
            Err(e) => return write_resp(&mut w, &fail(store_error(e))).await,
        };
        for e in &page.events {
            let line = FollowLine {
                event: wire::event(e, &epoch, &profile),
            };
            if let Ok(bytes) = encode_line(&line) {
                w.write_all(&bytes).await?;
            }
        }
        cursor = page.next.clone();
        if page.more {
            continue;
        }
        tokio::select! {
            r = shared.store.wait_for_events(&cursor) => {
                if let Err(e) = r {
                    return write_resp(&mut w, &fail(store_error(e))).await;
                }
            }
            n = reader.read_until(b'\n', &mut sink) => {
                // The client closed (or wrote): a follow ends with its connection.
                if matches!(n, Ok(0) | Err(_)) {
                    return Ok(());
                }
                sink.clear();
            }
        }
    }
}

/// `session.deliver` (wire.md section 7): one of a session's hooks (Claude's, or the waiter of
/// herd's Pi extension) asks for its next message, and the connection ends with the answer. The stop hook's is answered at once;
/// herd's waiter's when the executor has a message for the session, or with nothing when its
/// client goes or a later waiter of the session takes over. herdd tells the executor whether
/// it wrote the message, so a message the hook never got is not counted as delivered.
async fn deliver(
    shared: Arc<Shared>,
    req: herd_protocol::Request,
    mut reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    mut w: tokio::net::unix::OwnedWriteHalf,
) -> std::io::Result<()> {
    let id = req.id.clone();
    let fail = |error: ErrorBody| Response::Err {
        id: id.clone(),
        error,
    };
    if let Some(e) = req.version_error() {
        return write_resp(&mut w, &fail(e)).await;
    }
    let p: SessionDeliverParams = match dispatch::params(&req.params) {
        Ok(p) => p,
        Err(e) => return write_resp(&mut w, &fail(e)).await,
    };
    let wait = match p.hook.as_str() {
        "stop" => false,
        "wait" => true,
        _ => {
            return write_resp(
                &mut w,
                &fail(ErrorBody::bad_param("hook", "hook is stop or wait")),
            )
            .await
        }
    };
    let nothing = Response::Ok {
        id: id.clone(),
        result: wire::to_value(&SessionDeliverResult::default()),
    };
    // Only the live session herd started, on its own harness and harness session. Whether a
    // stop follows one herd's stop hook blocked is the executor's to say.
    let caller = dispatch::derive(&shared, req.ctx.as_ref(), Channel::Socket).await;
    let Some(s) = caller
        .session
        .clone()
        .filter(|_| caller.actor == ActorKind::Session)
    else {
        return write_resp(&mut w, &nothing).await;
    };
    let other_session = matches!(
        (&s.harness_session_id, &p.harness_session),
        (Some(row), Some(asked)) if row != asked
    );
    if s.state != SessionState::Live || p.harness != s.harness || other_session {
        return write_resp(&mut w, &nothing).await;
    }
    let Some(rx) = shared
        .executor()
        .and_then(|e| e.deliver(s.id.clone(), s.harness.clone(), wait, p.stop_hook_active))
    else {
        return write_resp(&mut w, &nothing).await;
    };
    let mut sink = Vec::new();
    let got = tokio::select! {
        r = rx => r.ok(),
        // The client closed (or wrote): nothing is handed to it any more.
        _ = reader.read_until(b'\n', &mut sink) => None,
    };
    match got {
        Some((text, ack)) => {
            let r = Response::Ok {
                id: id.clone(),
                result: wire::to_value(&SessionDeliverResult { text: Some(text) }),
            };
            let written = write_resp(&mut w, &r).await.is_ok() && w.flush().await.is_ok();
            let _ = ack.send(written);
            Ok(())
        }
        None => write_resp(&mut w, &nothing).await,
    }
}

use tokio::io::AsyncReadExt;

//! The blocking socket client: encode the request before connecting, one write, read one
//! line; timeouts; a connect refused with EPERM or EACCES is the sandbox (exit 4).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use herd_protocol::{
    decode_response, encode_line, ErrorBody, ErrorCode, FrameError, Request, Response,
};

/// Why a call did not get an answer.
#[derive(Debug)]
pub enum CallError {
    /// Nothing was sent: herdd is not reachable (`sandbox`: the connect was refused with
    /// EPERM or EACCES).
    Unreachable {
        /// The sandbox blocked the connect.
        sandbox: bool,
        /// Why.
        message: String,
    },
    /// The request was sent and no answer came back: the outcome is unknown.
    NoAnswer(String),
    /// The request line is over the limit (exit 6).
    TooLong,
}

impl CallError {
    /// The error a caller prints for it.
    pub fn to_error(&self) -> ErrorBody {
        match self {
            CallError::Unreachable {
                sandbox: true,
                message,
            } => ErrorBody::new(
                ErrorCode::Unavailable,
                format!("run this command outside the sandbox ({message})"),
            )
            .detail("what", "sandbox"),
            CallError::Unreachable { message, .. } => ErrorBody::new(
                ErrorCode::Unavailable,
                format!("herdd is not reachable: {message}"),
            )
            .detail("what", "herdd")
            .next("herd daemon"),
            CallError::NoAnswer(m) => {
                ErrorBody::new(ErrorCode::Unavailable, format!("no answer from herdd: {m}"))
                    .detail("what", "herdd")
            }
            CallError::TooLong => ErrorBody::new(
                ErrorCode::Precondition,
                "the request is longer than the 1 MiB line limit",
            )
            .detail("reason", "too_long"),
        }
    }
}

/// Connects (after the request is encoded) and writes the line.
pub fn send(socket: &Path, req: &Request, timeout: Duration) -> Result<UnixStream, CallError> {
    let line = encode_line(req).map_err(|e| match e {
        FrameError::TooLong(_) => CallError::TooLong,
        other => CallError::NoAnswer(format!("{other:?}")),
    })?;
    let mut s = UnixStream::connect(socket).map_err(|e| CallError::Unreachable {
        sandbox: matches!(e.raw_os_error(), Some(1) | Some(13)),
        message: e.to_string(),
    })?;
    let _ = s.set_read_timeout(Some(timeout.max(Duration::from_millis(1))));
    let _ = s.set_write_timeout(Some(timeout.max(Duration::from_millis(1))));
    s.write_all(&line)
        .map_err(|e| CallError::NoAnswer(e.to_string()))?;
    Ok(s)
}

/// Connects within `limit`: the connect runs on a helper thread, so a full backlog cannot
/// hold the caller longer than that (std has no connect timeout for Unix sockets).
fn connect_within(socket: &Path, limit: Duration) -> Result<UnixStream, CallError> {
    let (tx, rx) = std::sync::mpsc::channel();
    let path = socket.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(UnixStream::connect(path));
    });
    match rx.recv_timeout(limit.max(Duration::from_millis(1))) {
        Ok(Ok(s)) => Ok(s),
        Ok(Err(e)) => Err(CallError::Unreachable {
            sandbox: matches!(e.raw_os_error(), Some(1) | Some(13)),
            message: e.to_string(),
        }),
        Err(_) => Err(CallError::Unreachable {
            sandbox: false,
            message: format!("connect took longer than {} ms", limit.as_millis()),
        }),
    }
}

/// One request, one response, with the connect capped at `connect` (hooks, H1).
pub fn call_capped(
    socket: &Path,
    req: &Request,
    connect: Duration,
    timeout: Duration,
) -> Result<Response, CallError> {
    let line = encode_line(req).map_err(|e| match e {
        FrameError::TooLong(_) => CallError::TooLong,
        other => CallError::NoAnswer(format!("{other:?}")),
    })?;
    let mut s = connect_within(socket, connect)?;
    let _ = s.set_read_timeout(Some(timeout.max(Duration::from_millis(1))));
    let _ = s.set_write_timeout(Some(timeout.max(Duration::from_millis(1))));
    s.write_all(&line)
        .map_err(|e| CallError::NoAnswer(e.to_string()))?;
    read_one(s)
}

fn read_one(s: UnixStream) -> Result<Response, CallError> {
    let mut r = BufReader::new(s);
    let mut line = Vec::new();
    match r.read_until(b'\n', &mut line) {
        Ok(0) => Err(CallError::NoAnswer("connection closed".into())),
        Ok(_) => decode_response(&line).map_err(|e| CallError::NoAnswer(format!("{e:?}"))),
        Err(e) => Err(CallError::NoAnswer(e.to_string())),
    }
}

/// One request, one response.
pub fn call(socket: &Path, req: &Request, timeout: Duration) -> Result<Response, CallError> {
    let s = send(socket, req, timeout)?;
    read_one(s)
}

/// A follow: the first response, then one line per event until the connection ends.
pub fn follow(
    socket: &Path,
    req: &Request,
    mut on_line: impl FnMut(&[u8]) -> bool,
) -> Result<Response, CallError> {
    let s = send(socket, req, Duration::from_secs(5))?;
    let _ = s.set_read_timeout(None);
    let mut r = BufReader::new(s);
    let mut line = Vec::new();
    let first = match r.read_until(b'\n', &mut line) {
        Ok(0) => return Err(CallError::NoAnswer("connection closed".into())),
        Ok(_) => decode_response(&line).map_err(|e| CallError::NoAnswer(format!("{e:?}")))?,
        Err(e) => return Err(CallError::NoAnswer(e.to_string())),
    };
    if matches!(first, Response::Err { .. }) {
        return Ok(first);
    }
    loop {
        line.clear();
        match r.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return Ok(first),
            Ok(_) => {
                if !on_line(&line) {
                    return Ok(first);
                }
            }
        }
    }
}

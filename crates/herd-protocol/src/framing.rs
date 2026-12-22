//! Newline-delimited JSON framing on the Unix socket (wire.md section 1).

use std::fmt;

use serde::Serialize;
use serde_json::Value;

use crate::envelope::{ErrorBody, ErrorCode, Request, Response, LINE_LIMIT};

/// Why a line could not be encoded or decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The line is longer than [`LINE_LIMIT`] bytes (the length is given).
    TooLong(usize),
    /// Not JSON, or not of the expected shape.
    Json(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::TooLong(n) => {
                write!(
                    f,
                    "line of {n} bytes is over the limit of {LINE_LIMIT} bytes"
                )
            }
            FrameError::Json(m) => write!(f, "bad line: {m}"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Encodes one value as compact JSON plus `\n`. A line whose JSON is longer than
/// [`LINE_LIMIT`] is refused, so the CLI can check the size before it connects.
pub fn encode_line<T: Serialize>(v: &T) -> Result<Vec<u8>, FrameError> {
    let mut out = serde_json::to_vec(v).map_err(|e| FrameError::Json(e.to_string()))?;
    if out.len() > LINE_LIMIT {
        return Err(FrameError::TooLong(out.len()));
    }
    out.push(b'\n');
    Ok(out)
}

fn trim_newline(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Decodes one request line (with or without its newline).
///
/// On failure it returns the id it could recover (`""` when the line is not JSON or has no
/// string id, wire.md section 2) and the `bad_request` error to answer with.
pub fn decode_request(line: &[u8]) -> Result<Request, (String, ErrorBody)> {
    let line = trim_newline(line);
    if line.len() > LINE_LIMIT {
        return Err((
            String::new(),
            ErrorBody::new(
                ErrorCode::BadRequest,
                format!(
                    "line of {} bytes is over the limit of {LINE_LIMIT} bytes",
                    line.len()
                ),
            )
            .detail("limit", LINE_LIMIT as u64),
        ));
    }
    let value: Value = serde_json::from_slice(line).map_err(|e| {
        (
            String::new(),
            ErrorBody::new(ErrorCode::BadRequest, format!("not JSON: {e}")),
        )
    })?;
    let Value::Object(map) = value else {
        return Err((
            String::new(),
            ErrorBody::new(ErrorCode::BadRequest, "a request is a JSON object"),
        ));
    };
    let id = match map.get("id") {
        Some(Value::String(id)) => id.clone(),
        _ => {
            return Err((
                String::new(),
                ErrorBody::new(ErrorCode::BadRequest, "a request needs a string id")
                    .detail("param", "id"),
            ))
        }
    };
    if let Some(p) = map.get("params") {
        if !p.is_object() {
            return Err((
                id,
                ErrorBody::new(ErrorCode::BadRequest, "params must be an object")
                    .detail("param", "params"),
            ));
        }
    }
    match map.get("method") {
        Some(Value::String(_)) => {}
        _ => {
            return Err((
                id,
                ErrorBody::new(ErrorCode::BadRequest, "a request needs a string method")
                    .detail("param", "method"),
            ))
        }
    }
    serde_json::from_value::<Request>(Value::Object(map)).map_err(|e| {
        (
            id,
            ErrorBody::new(ErrorCode::BadRequest, format!("bad request: {e}")),
        )
    })
}

/// Decodes one response line (with or without its newline).
pub fn decode_response(line: &[u8]) -> Result<Response, FrameError> {
    let line = trim_newline(line);
    if line.len() > LINE_LIMIT {
        return Err(FrameError::TooLong(line.len()));
    }
    serde_json::from_slice(line).map_err(|e| FrameError::Json(e.to_string()))
}

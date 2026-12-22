//! Framing: one JSON object per line.
//!
//! herdr reads ONE request line per connection, answers with one line and
//! closes; only `events.subscribe` keeps the connection open and then pushes
//! one event per line (`src/api/server.rs:328-520`, `:914-994`). A request
//! line may be at most 1 MiB (`MAX_INITIAL_REQUEST_BYTES`, `:34`).

use serde::Serialize;
use serde_json::Value;

use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::events::Event;
use crate::methods::ResultPayload;

/// Largest request line herdr accepts (`src/api/server.rs:34`).
pub const MAX_REQUEST_LINE_BYTES: usize = 1024 * 1024;

/// Encodes a request line (without the trailing newline).
/// herdr: `Request { id, #[serde(flatten)] method }`, `src/api/schema.rs:36`.
pub fn encode_request<P: Serialize>(id: &str, method: &str, params: &P) -> Result<String> {
    let encode = |source| Error::Encode {
        method: method.to_owned(),
        source,
    };
    let params = serde_json::to_value(params).map_err(encode)?;
    serde_json::to_string(&serde_json::json!({
        "id": id,
        "method": method,
        "params": params,
    }))
    .map_err(encode)
}

/// One decoded line from herdr.
// Lines are short-lived; boxing the event would only complicate matching.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    /// `{"id": ..., "result": {...}}`
    Success { id: String, result: Value },
    /// `{"id": ..., "error": {"code": ..., "message": ...}}`
    Failure {
        id: String,
        code: ErrorCode,
        message: String,
    },
    /// `{"event": ..., "data": ...}`
    Event(Event),
}

/// Decodes one line. `method` is only used to label errors.
pub fn decode_line(method: &str, line: &str) -> Result<Line> {
    let protocol = |detail: String| Error::Protocol {
        method: method.to_owned(),
        detail,
    };
    let value: Value = serde_json::from_str(line.trim())
        .map_err(|err| protocol(format!("not JSON ({err}): {}", snippet(line))))?;
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if let Some(error) = value.get("error") {
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Ok(Line::Failure {
            id,
            code: ErrorCode::from_wire(code),
            message: message.to_owned(),
        });
    }
    if let Some(result) = value.get("result") {
        return Ok(Line::Success {
            id,
            result: result.clone(),
        });
    }
    if let Some(event) = Event::from_envelope(&value) {
        return Ok(Line::Event(event));
    }
    Err(protocol(format!(
        "neither a response nor an event: {}",
        snippet(line)
    )))
}

/// Decodes a `result` object into the typed payload of `method`.
pub fn decode_result<R: ResultPayload>(method: &str, result: Value) -> Result<R> {
    let got = result
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if got != R::TYPE {
        return Err(Error::UnexpectedResult {
            method: method.to_owned(),
            expected: R::TYPE,
            got: got.to_owned(),
        });
    }
    serde_json::from_value(result).map_err(|source| Error::Decode {
        method: method.to_owned(),
        source,
    })
}

pub(crate) fn api_error(method: &str, code: ErrorCode, message: String) -> Error {
    Error::Api(ApiError {
        method: method.to_owned(),
        code,
        message,
    })
}

fn snippet(line: &str) -> String {
    const MAX: usize = 200;
    let line = line.trim();
    if line.len() <= MAX {
        return line.to_owned();
    }
    let mut end = MAX;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

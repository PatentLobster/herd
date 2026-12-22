//! herd's wire protocol, one definition for the CLI, herdd, the store and the executor.
//!
//! - [`values`]: the value sets of data.md and wire.md (moved from `herd_store::model`).
//! - [`ids`]: identifier forms, cursors, `since`, ULIDs.
//! - [`time`]: RFC 3339 times with milliseconds.
//! - [`envelope`]: request, response, error, versions, exit codes (wire.md sections 2, 4, 10).
//! - [`methods`]: method names, and the event methods that stay open until api 1.
//! - [`types`]: method params and results.
//! - [`kinds`]: typed params of the command kinds the skeleton runs.
//! - [`framing`], [`sse`]: the socket's line framing and the SSE framing.
//! - [`home`]: the `HERD_HOME` layout and placement rule P1a.
//! - [`spool`]: the spool file format.
//! - [`act`]: the act check's plain data.
//!
//! Contract: `docs/reference/` DRAFT api 0, revision 3.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod act;
pub mod envelope;
pub mod framing;
pub mod home;
pub mod ids;
pub mod kinds;
pub mod methods;
pub mod spool;
pub mod sse;
pub mod time;
pub mod types;
pub mod values;

pub use envelope::{
    exit, exit_for_status, Ctx, ErrorBody, ErrorCode, Request, Response, API, LINE_LIMIT, REV,
};
pub use framing::{decode_request, decode_response, encode_line, FrameError};
pub use home::{Home, PlacementError};
pub use ids::{Cursor, Ms, Since};
pub use sse::{sse_event, sse_gap, SSE_KEEPALIVE};
pub use time::{format_ms, parse_ms};
pub use values::*;

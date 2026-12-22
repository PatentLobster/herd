//! Typed async client for the [herdr](https://github.com/herdrdev/herdr)
//! socket API.
//!
//! * Transport: newline-delimited JSON over herdr's Unix socket. The herdr
//!   CLI is never run.
//! * The socket path is always passed in. There is no default path.
//! * Decoding is tolerant, so a newer herdr does not break the client:
//!   unknown fields are ignored, unknown enum values become `Other(..)`,
//!   optional fields default.
//! * Compatibility is decided per method by [`Client::probe`], not by a
//!   version comparison.
//!
//! ```no_run
//! # async fn demo() -> herdr_client::Result<()> {
//! use herdr_client::{Client, Method};
//!
//! let client = Client::new("/path/to/herdr.sock");
//! let capabilities = client.probe().await?;
//! if capabilities.supports(Method::AgentList) {
//!     for agent in client.agent_list().await? {
//!         println!("{} {} {}", agent.pane_id, agent.terminal_id, agent.agent_status);
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! `README.md` covers testing, the vendored schema and `herdr-probe`.

mod client;
mod error;
mod events;
mod methods;
mod open_enum;
mod probe;
mod stream;
pub mod terminal;
mod types;
pub mod wire;

#[cfg(feature = "fake-server")]
pub mod fake;

pub use client::{Client, ClientConfig};
pub use error::{ApiError, Error, ErrorCode, Result};
pub use events::{
    Event, EventsSubscribeParams, LifecycleKind, OutputMatch, PaneAgentStatusChangedEvent,
    PaneOutputMatchedEvent, PaneScrollChangedEvent, Subscription,
};
#[doc(hidden)]
pub use methods::contract;
pub use methods::{
    AgentInfoResult, AgentListResult, AgentPrompted, AgentStarted, LayoutExportResult,
    LayoutSplitRatioSet, Method, NotificationShown, OkResult, PaneInfoResult, PaneLayoutResult,
    PaneListResult, PaneMoveOutcome, PaneProcessInfoResult, PaneReadOutcome, PaneResizeOutcome,
    PaneSwapOutcome, Pong, ResultPayload, SnapshotResult, SubscriptionStarted, TabCreated,
    TabInfoResult, TabListResult, WorkspaceCreated, WorkspaceListResult,
};
pub use probe::{
    parse_method_listing, Capabilities, ProbeOptions, ProbeSource, Support, PROBE_METHOD,
};
pub use stream::{EventStream, ReconnectPolicy, Signal, Subscriber};
pub use terminal::{
    TerminalControl, TerminalEvent, TerminalFrame, TerminalInput, TerminalSize, TerminalStream,
};
pub use types::*;

/// The herdr version whose source and schema this crate was written against.
pub const HERDR_REFERENCE_VERSION: &str = "0.9.5";

/// The vendored copy of herdr's bundled API schema
/// (`docs/next/api/herdr-api.schema.json` at tag v0.9.5).
pub const VENDORED_SCHEMA_JSON: &str = include_str!("../schema/herdr-api.schema.json");

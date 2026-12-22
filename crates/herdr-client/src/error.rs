//! Errors of the client.

use std::path::PathBuf;
use std::time::Duration;

use crate::open_enum::open_enum;

open_enum! {
    /// `error.code` of a herdr error response.
    ///
    /// herdr has no central list of codes; they are string literals at the
    /// call sites (`src/api/server.rs`, `src/api/subscriptions.rs`,
    /// `src/app/api/*.rs`). These are the ones the methods of this crate can
    /// return. Anything else decodes to `Other`.
    pub enum ErrorCode {
        /// Request line could not be decoded: unknown method, missing or
        /// mistyped params (`src/api/server.rs:370`).
        InvalidRequest = "invalid_request",
        /// Used by herdr 0.9.5 only for the retired `pane.graphics.*` methods
        /// (`src/api/server.rs:289`).
        UnknownMethod = "unknown_method",
        InvalidParams = "invalid_params",
        /// A subscription fell behind the retained history (512 events); the
        /// connection is closed after this error (`src/api/subscriptions.rs:332`).
        EventsLost = "events_lost",
        /// Server is shutting down or its app loop did not answer
        /// (`src/api/server.rs:596`, `:1076`, `:1110`).
        ServerUnavailable = "server_unavailable",
        InternalError = "internal_error",
        Timeout = "timeout",
        PaneNotFound = "pane_not_found",
        TabNotFound = "tab_not_found",
        WorkspaceNotFound = "workspace_not_found",
        AgentNotFound = "agent_not_found",
        LayoutNotFound = "layout_not_found",
        SplitNotFound = "split_not_found",
        InvalidRatio = "invalid_ratio",
        PaneLayoutUnavailable = "pane_layout_unavailable",
        TabMoveFailed = "tab_move_failed",
        TabCreateFailed = "tab_create_failed",
        TabCloseFailed = "tab_close_failed",
        /// Closing the tab or pane would close a worktree group.
        ConfirmationRequired = "confirmation_required",
        PaneSplitFailed = "pane_split_failed",
        PaneMoveFailed = "pane_move_failed",
        InvalidPaneSwap = "invalid_pane_swap",
        PaneSendFailed = "pane_send_failed",
        InvalidKey = "invalid_key",
        /// The agent waits for interactive input; nothing was typed.
        AgentBlocked = "agent_blocked",
        AgentNotReady = "agent_not_ready",
        EmptyAgentPrompt = "empty_agent_prompt",
        AgentPromptFailed = "agent_prompt_failed",
        AgentTargetAmbiguous = "agent_target_ambiguous",
        AgentNameTaken = "agent_name_taken",
        InvalidAgentName = "invalid_agent_name",
        UnsupportedAgentKind = "unsupported_agent_kind",
        InvalidAgentArgument = "invalid_agent_argument",
        InvalidAgentTimeout = "invalid_agent_timeout",
        AgentPaneNotFound = "agent_pane_not_found",
        AgentPaneBusy = "agent_pane_busy",
        AgentPaneUnavailable = "agent_pane_unavailable",
        AgentLaunchPending = "agent_launch_pending",
        AgentStartInputFailed = "agent_start_input_failed",
        InvalidAgent = "invalid_agent",
        InvalidResumeArgv = "invalid_resume_argv",
        ResumeNotAccepted = "resume_not_accepted",
        InvalidMetadataSource = "invalid_metadata_source",
        InvalidMetadataToken = "invalid_metadata_token",
        InvalidMetadataTtl = "invalid_metadata_ttl",
        InvalidRegex = "invalid_regex",
        /// `pane.move` into a tab: the `target_pane_id` is not in that tab
        /// (`src/app/api/panes.rs:1079`, `:1088`).
        TargetPaneNotFound = "target_pane_not_found",
        /// `agent.prompt` with `wait`: the agent went away while herdr waited
        /// (`src/api/wait.rs:683`).
        AgentNotRunning = "agent_not_running",
        InvalidMetadataRequest = "invalid_metadata_request",
        InvalidStateLabel = "invalid_state_label",
        MetadataSequenceSourceLimit = "metadata_sequence_source_limit",
        MetadataTokenLimit = "metadata_token_limit",
    }
}

/// A herdr error response: `{"id": ..., "error": {"code": ..., "message": ...}}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    /// The method the request was for.
    pub method: String,
    pub code: ErrorCode,
    pub message: String,
}

impl ApiError {
    /// True when the server rejected the request because it does not know the
    /// method.
    ///
    /// herdr 0.9.5 answers an unknown method with code `invalid_request` and
    /// serde's `unknown variant` text (`src/api/server.rs:350-373`); the
    /// retired graphics methods use code `unknown_method`.
    pub fn is_unsupported_method(&self) -> bool {
        match self.code {
            ErrorCode::UnknownMethod => true,
            ErrorCode::InvalidRequest => {
                self.message
                    .contains(&format!("unknown variant `{}`", self.method))
                    || self.message.contains("unknown method")
            }
            _ => false,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {} ({})", self.method, self.message, self.code)
    }
}

/// Everything a call can fail with.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The socket could not be connected (no server, wrong path, no
    /// permission, or the connect timeout ran out: `source` is then of kind
    /// `TimedOut`). Nothing was sent.
    #[error("cannot connect to herdr socket {path}: {source}")]
    Connect {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("i/o error during {method}: {source}")]
    Io {
        method: String,
        #[source]
        source: std::io::Error,
    },
    /// No answer within the request timeout. The request had been sent (or
    /// was being sent); see [`Error::is_outcome_unknown`].
    #[error("{method} timed out after {after:?}")]
    Timeout { method: String, after: Duration },
    /// The server closed the connection without a (complete) response line.
    #[error("herdr closed the connection during {method}")]
    ConnectionClosed { method: String },
    /// A line that is not valid JSON, or not a response/event shape.
    #[error("unexpected line from herdr during {method}: {detail}")]
    Protocol { method: String, detail: String },
    /// The request line would exceed herdr's 1 MiB limit; nothing was sent.
    #[error("{method} request is {size} bytes, over herdr's limit of {limit}")]
    RequestTooLarge {
        method: String,
        size: usize,
        limit: usize,
    },
    /// A response line longer than the configured limit.
    #[error("response to {method} exceeds {limit} bytes")]
    ResponseTooLarge { method: String, limit: usize },
    /// herdr answered with an error response.
    #[error("herdr error: {0}")]
    Api(ApiError),
    /// The `result.type` is not the one this method returns in herdr 0.9.5.
    #[error("{method} returned result type {got:?}, expected {expected:?}")]
    UnexpectedResult {
        method: String,
        expected: &'static str,
        got: String,
    },
    /// The result has the expected type but a field could not be decoded.
    #[error("cannot decode {method} result: {source}")]
    Decode {
        method: String,
        #[source]
        source: serde_json::Error,
    },
    /// Request parameters could not be encoded.
    #[error("cannot encode {method} params: {source}")]
    Encode {
        method: String,
        #[source]
        source: serde_json::Error,
    },
    /// herdr refused a terminal stream at its hello, with its reason: most often another
    /// client protocol version than this crate's
    /// ([`crate::terminal::PROTOCOL_VERSION`]).
    #[error("herdr refused {method}: {reason}")]
    TerminalRefused { method: String, reason: String },
}

impl Error {
    /// The herdr error code, for [`Error::Api`].
    pub fn code(&self) -> Option<&ErrorCode> {
        match self {
            Error::Api(error) => Some(&error.code),
            _ => None,
        }
    }

    /// The server does not have this method; degrade instead of failing.
    pub fn is_unsupported_method(&self) -> bool {
        matches!(self, Error::Api(error) if error.is_unsupported_method())
    }

    /// The subscription fell behind: resubscribe and re-read `session.snapshot`.
    pub fn is_events_lost(&self) -> bool {
        self.code() == Some(&ErrorCode::EventsLost)
    }

    /// The addressed pane, tab, workspace, agent, layout or split does not exist.
    pub fn is_not_found(&self) -> bool {
        matches!(
            self.code(),
            Some(
                ErrorCode::PaneNotFound
                    | ErrorCode::TargetPaneNotFound
                    | ErrorCode::TabNotFound
                    | ErrorCode::WorkspaceNotFound
                    | ErrorCode::AgentNotFound
                    | ErrorCode::AgentPaneNotFound
                    | ErrorCode::LayoutNotFound
                    | ErrorCode::SplitNotFound
            )
        )
    }

    /// The request was sent, but no usable answer came back, so the client
    /// cannot say whether herdr ran it: [`Error::Timeout`],
    /// [`Error::ConnectionClosed`], [`Error::Io`], [`Error::Protocol`] and
    /// [`Error::ResponseTooLarge`].
    ///
    /// This matters for calls that are not safe to repeat: `pane.send_text`,
    /// `pane.send_keys`, `pane.send_input`, `agent.prompt`, `agent.start`,
    /// `tab.create`, `pane.split`. After such an error do NOT send the
    /// request again blindly, or the same line is typed twice. Read the
    /// state first (`pane.read`, `agent.get`, `session.snapshot`) and decide
    /// from what is there.
    ///
    /// False for [`Error::Connect`] and [`Error::RequestTooLarge`] (nothing
    /// was sent), for [`Error::Api`] (herdr answered: it refused), and for
    /// [`Error::Decode`] and [`Error::UnexpectedResult`] (herdr answered
    /// with a success this client could not read: the request DID run).
    pub fn is_outcome_unknown(&self) -> bool {
        matches!(
            self,
            Error::Timeout { .. }
                | Error::ConnectionClosed { .. }
                | Error::Io { .. }
                | Error::Protocol { .. }
                | Error::ResponseTooLarge { .. }
        )
    }

    /// No usable server behind the socket right now: connect failed, the
    /// connection dropped, or herdr reported `server_unavailable`.
    pub fn is_server_unavailable(&self) -> bool {
        match self {
            Error::Connect { .. } | Error::ConnectionClosed { .. } => true,
            Error::Io { .. } => true,
            Error::Api(error) => error.code == ErrorCode::ServerUnavailable,
            _ => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

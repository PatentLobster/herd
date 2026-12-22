//! The request, response and error envelope (wire.md section 2), versions (section 4), error
//! codes and CLI exit codes (section 10).

use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::values::{CommandStatus, ParseError};

/// The protocol's major version. Stays 0 until the protocol is frozen as 1 (wire.md section 4,
/// rule 4).
pub const API: u32 = 0;
/// The revision within api 0, raised on every breaking change (wire.md section 4, rule 4).
pub const REV: u32 = 3;
/// The longest line either side accepts, in bytes, without the newline (wire.md section 1).
pub const LINE_LIMIT: usize = 1 << 20;

/// One request (wire.md section 2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Chosen by the client; echoed in the response.
    pub id: String,
    /// A dotted method name ([`crate::methods`]).
    pub method: String,
    /// The method's params; `{}` when absent.
    #[serde(default)]
    pub params: Map<String, Value>,
    /// The api the client was built for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<u32>,
    /// The revision the client was built for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u32>,
    /// Where the call comes from: evidence, not a claim (wire.md section 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctx: Option<Ctx>,
}

impl Request {
    /// A request carrying this build's `api` and `rev`, without `ctx`.
    pub fn new(
        id: impl Into<String>,
        method: impl Into<String>,
        params: Map<String, Value>,
    ) -> Request {
        Request {
            id: id.into(),
            method: method.into(),
            params,
            api: Some(API),
            rev: Some(REV),
            ctx: None,
        }
    }

    /// The same request with `ctx` set.
    pub fn with_ctx(mut self, ctx: Ctx) -> Request {
        self.ctx = Some(ctx);
        self
    }

    /// `api_mismatch` when the request names an `api` or `rev` other than this build's. A
    /// request that omits both is served under versioning rules 1 to 3 (wire.md section 4).
    pub fn version_error(&self) -> Option<ErrorBody> {
        let api_bad = self.api.is_some_and(|a| a != API);
        let rev_bad = self.rev.is_some_and(|r| r != REV);
        if !api_bad && !rev_bad {
            return None;
        }
        Some(
            ErrorBody::new(
                ErrorCode::ApiMismatch,
                format!(
                    "the client speaks api {} rev {}, herdd api {API} rev {REV}",
                    self.api.map_or("-".to_string(), |a| a.to_string()),
                    self.rev.map_or("-".to_string(), |r| r.to_string())
                ),
            )
            .detail("server_api", API)
            .detail("server_rev", REV)
            .next("restart herdd"),
        )
    }
}

/// Where a call comes from, filled by the CLI (only in `herd::ctx`) from herdr's pane variable,
/// herd's session variable, the working directory and the harness id variable a manifest names
/// (wire.md section 2). Unknown keys are ignored (wire.md section 4, rule 2).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ctx {
    /// herd's session id from the pane's environment, when it has the session id form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// herdr's pane id from the pane's environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    /// The caller's working directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The harness's own session id, from the variable in `[session].id_env`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<String>,
    /// The name of the variable `harness_session` was taken from (additive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session_var: Option<String>,
    /// The per-run token of a command rule's program, from `HERD_RULE_RUN` (additive).
    /// herdd records the run as the cause of what the call files; an unknown
    /// token is ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_run: Option<String>,
}

/// One response: `{"id","result"}` or `{"id","error"}` (wire.md section 2).
#[derive(Clone, Debug, PartialEq)]
pub enum Response {
    /// Success.
    Ok {
        /// The request's id.
        id: String,
        /// The method's result object.
        result: Value,
    },
    /// Failure.
    Err {
        /// The request's id, or `""` when it could not be read.
        id: String,
        /// The error.
        error: ErrorBody,
    },
}

impl Response {
    /// The id the response answers.
    pub fn id(&self) -> &str {
        match self {
            Response::Ok { id, .. } | Response::Err { id, .. } => id,
        }
    }

    /// The result, or the error.
    pub fn into_result(self) -> Result<Value, ErrorBody> {
        match self {
            Response::Ok { result, .. } => Ok(result),
            Response::Err { error, .. } => Err(error),
        }
    }
}

impl Serialize for Response {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(Some(2))?;
        match self {
            Response::Ok { id, result } => {
                m.serialize_entry("id", id)?;
                m.serialize_entry("result", result)?;
            }
            Response::Err { id, error } => {
                m.serialize_entry("id", id)?;
                m.serialize_entry("error", error)?;
            }
        }
        m.end()
    }
}

impl<'de> Deserialize<'de> for Response {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // Through a plain map, never an untagged enum: serde's buffered paths break numbers
        // under serde_json's `arbitrary_precision`.
        let mut map = Map::<String, Value>::deserialize(d)?;
        let id = match map.remove("id") {
            Some(Value::String(id)) => id,
            _ => return Err(D::Error::custom("response without a string id")),
        };
        match (map.remove("result"), map.remove("error")) {
            (Some(result), None) => Ok(Response::Ok { id, result }),
            (None, Some(error)) => {
                let error = ErrorBody::deserialize(error).map_err(D::Error::custom)?;
                Ok(Response::Err { id, error })
            }
            _ => Err(D::Error::custom(
                "a response has exactly one of result and error",
            )),
        }
    }
}

/// The error object (wire.md section 2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// The stable code; clients branch on this only.
    pub code: ErrorCode,
    /// One line for a person.
    pub message: String,
    /// Machine-readable specifics; additive.
    #[serde(default)]
    pub detail: Map<String, Value>,
    /// The command to run next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

impl ErrorBody {
    /// An error with an empty `detail` and no `next`.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> ErrorBody {
        ErrorBody {
            code,
            message: message.into(),
            detail: Map::new(),
            next: None,
        }
    }

    /// Adds one `detail` field.
    pub fn detail(mut self, key: &str, value: impl Into<Value>) -> ErrorBody {
        self.detail.insert(key.to_string(), value.into());
        self
    }

    /// Sets `next`.
    pub fn next(mut self, next: impl Into<String>) -> ErrorBody {
        self.next = Some(next.into());
        self
    }

    /// `bad_request` naming the param, as herdd answers a value that failed validation.
    pub fn bad_param(param: &str, message: impl Into<String>) -> ErrorBody {
        ErrorBody::new(ErrorCode::BadRequest, message).detail("param", param)
    }

    /// The CLI exit code of this error.
    pub fn exit_code(&self) -> u8 {
        self.code.exit_code()
    }
}

impl fmt::Display for ErrorBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ErrorBody {}

impl From<ParseError> for ErrorBody {
    fn from(e: ParseError) -> ErrorBody {
        ErrorBody::new(ErrorCode::BadRequest, e.to_string())
    }
}

macro_rules! error_codes {
    ($($var:ident => $s:literal => $exit:expr),* $(,)?) => {
        /// The error codes of wire.md section 10, a frozen set.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum ErrorCode { $(#[doc = concat!("`", $s, "`")] $var),* }

        impl ErrorCode {
            /// Every code.
            pub const ALL: &'static [ErrorCode] = &[$(ErrorCode::$var),*];

            /// The wire form.
            pub fn as_str(self) -> &'static str {
                match self { $(ErrorCode::$var => $s),* }
            }

            /// The CLI exit code (wire.md section 10).
            pub fn exit_code(self) -> u8 {
                match self { $(ErrorCode::$var => $exit),* }
            }

            /// Parses the wire form.
            pub fn parse(s: &str) -> Result<ErrorCode, ParseError> {
                match s {
                    $($s => Ok(ErrorCode::$var),)*
                    _ => Err(ParseError::new("error code", s)),
                }
            }
        }
    };
}

error_codes!(
    Internal => "internal" => exit::ERROR,
    BadRequest => "bad_request" => exit::USAGE,
    Refused => "refused" => exit::REFUSED,
    OwnerRequired => "owner_required" => exit::REFUSED,
    Unauthorized => "unauthorized" => exit::REFUSED,
    Unavailable => "unavailable" => exit::UNAVAILABLE,
    NotFound => "not_found" => exit::NOT_FOUND,
    Precondition => "precondition" => exit::PRECONDITION,
    IdConflict => "id_conflict" => exit::PRECONDITION,
    UnknownMethod => "unknown_method" => exit::UNSUPPORTED,
    Unsupported => "unsupported" => exit::UNSUPPORTED,
    ApiMismatch => "api_mismatch" => exit::UNSUPPORTED,
    Gap => "gap" => exit::GAP,
);

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ErrorCode {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ErrorCode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<str>::deserialize(d)?;
        ErrorCode::parse(&s).map_err(D::Error::custom)
    }
}

/// CLI exit codes (wire.md section 10). Codes above 10 are not used.
pub mod exit {
    /// Done; also a spooled record.
    pub const OK: u8 = 0;
    /// Internal error, or a command that ended `failed` or `unknown`.
    pub const ERROR: u8 = 1;
    /// Bad arguments, also from `bad_request`.
    pub const USAGE: u8 = 2;
    /// `refused`, `owner_required`, `unauthorized`; a command `refused`, `dismissed` or
    /// `observed`.
    pub const REFUSED: u8 = 3;
    /// herdd unreachable and the verb cannot be spooled; herdr or the forge unreachable.
    pub const UNAVAILABLE: u8 = 4;
    /// Not found; also a verb that defaults to the caller's item from a `local` caller.
    pub const NOT_FOUND: u8 = 5;
    /// Precondition, `id_conflict`, a command that `expired`.
    pub const PRECONDITION: u8 = 6;
    /// The daemon lacks the method, kind or capability, or runs another `rev`.
    pub const UNSUPPORTED: u8 = 7;
    /// The command is stored and not finished.
    pub const WAITING: u8 = 8;
    /// The cursor is no longer valid.
    pub const GAP: u8 = 9;
    /// `herd events --wait`: nothing arrived in time.
    pub const TIMEOUT: u8 = 10;
}

/// The exit code for a command in this status (wire.md section 10): done 0; failed and
/// unknown 1; refused, dismissed and observed 3; expired 6; suggested, approved and running 8.
pub fn exit_for_status(status: CommandStatus) -> u8 {
    match status {
        CommandStatus::Done => exit::OK,
        CommandStatus::Failed | CommandStatus::Unknown => exit::ERROR,
        CommandStatus::Refused | CommandStatus::Dismissed | CommandStatus::Observed => {
            exit::REFUSED
        }
        CommandStatus::Expired => exit::PRECONDITION,
        CommandStatus::Suggested | CommandStatus::Approved | CommandStatus::Running => {
            exit::WAITING
        }
    }
}

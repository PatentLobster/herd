//! Capability probing: which methods does this server have?
//!
//! herdr's JSON API has no version handshake. Its docs say "JSON API clients
//! should ignore unknown fields and handle unsupported methods as normal
//! errors" (`socket-api.mdx`, "Protocol stability"), and `ping` reports a
//! binary protocol number that does not gate this API. So the client asks the
//! server what it knows instead of comparing versions.
//!
//! How, against herdr 0.9.5 (`src/api/server.rs:350-376`): a request line is
//! decoded with serde into `Request { id, #[serde(flatten)] method: Method }`
//! before anything is dispatched. A method name the server does not know
//! fails that decode, and the server answers
//!
//! ```text
//! {"id":"…","error":{"code":"invalid_request","message":"invalid request: unknown variant `x`, expected one of `ping`, `server.stop`, …"}}
//! ```
//!
//! The message lists every method name of the server. One request with a
//! made-up method name therefore yields the full method list and cannot have
//! a side effect, because it never reaches the app.
//!
//! If a server does not answer in that form, the methods stay `Unknown` and a
//! caller degrades on first use through [`Error::is_unsupported_method`].
//!
//! [`ProbeOptions::per_method_fallback`] (off by default) asks further: it
//! sends each READ-ONLY method of this client with `"params": 0`. On herdr
//! 0.9.5 that can never decode (params are structs), so nothing is
//! dispatched. The answers are compared with two references taken the same
//! way: a made-up method (what "unknown method" looks like on this server)
//! and `ping` (what "known method, bad params" looks like). A method that is
//! rejected exactly like the made-up one is unsupported. When the two
//! references look the same the server gives nothing to tell them apart and
//! every method stays `Unknown`.
//!
//! Methods that change state or type into a pane ([`Method::is_mutating`])
//! are never sent by the probe, in either mode. A server that is different
//! enough to word its errors differently might also accept `0` as "all
//! defaults", and `tab.create` and `pane.swap` have only optional params.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::client::Client;
use crate::error::{Error, ErrorCode, Result};
use crate::methods::{Method, Pong};
use crate::types::ServerCapabilities;

/// A method name no herdr has; used to make the server list its methods.
pub const PROBE_METHOD: &str = "herdr_client.capability_probe";

/// Support state of one method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    Supported,
    Unsupported,
    /// The server gave no usable answer; find out by calling the method and
    /// checking [`Error::is_unsupported_method`].
    Unknown,
}

/// How the method list was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeSource {
    /// From the method list in the unknown-method error (one request).
    MethodListing,
    /// One request per read-only method with undecodable params; mutating
    /// methods were not probed and are [`Support::Unknown`].
    PerMethod,
    /// Only `ping` answered; method support is unknown.
    PingOnly,
}

/// Options of [`Client::probe_with`]. The default sends `ping` and the one
/// made-up method name, nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProbeOptions {
    /// When the method listing cannot be read, probe each read-only method
    /// on its own with params that cannot decode. Off by default. Mutating
    /// methods are never probed; they stay [`Support::Unknown`].
    pub per_method_fallback: bool,
}

/// What a server can do.
#[derive(Debug, Clone, PartialEq)]
pub struct Capabilities {
    /// herdr version string from `ping`.
    pub version: String,
    /// herdr's binary protocol number from `ping`. Informational only.
    pub protocol: u32,
    /// The `capabilities` object of `ping` (absent on older servers).
    pub server: Option<ServerCapabilities>,
    pub source: ProbeSource,
    /// Every method name the server listed, when [`ProbeSource::MethodListing`].
    pub server_methods: Option<Vec<String>>,
    methods: BTreeMap<Method, Support>,
}

impl Capabilities {
    /// Support state of a method of this client.
    pub fn support(&self, method: Method) -> Support {
        self.methods
            .get(&method)
            .copied()
            .unwrap_or(Support::Unknown)
    }

    /// True only when the server is known to have the method.
    pub fn supports(&self, method: Method) -> bool {
        self.support(method) == Support::Supported
    }

    /// Methods of this client the server is known not to have.
    pub fn unsupported(&self) -> Vec<Method> {
        self.with_state(Support::Unsupported)
    }

    /// Methods whose support could not be determined.
    pub fn unknown(&self) -> Vec<Method> {
        self.with_state(Support::Unknown)
    }

    /// All methods of this client with their state, in declaration order.
    pub fn methods(&self) -> impl Iterator<Item = (Method, Support)> + '_ {
        Method::ALL
            .iter()
            .map(|method| (*method, self.support(*method)))
    }

    /// Whether the server lists a method by wire name, including methods this
    /// client has no typed call for. `None` when no listing was obtained.
    pub fn server_has(&self, method_name: &str) -> Option<bool> {
        self.server_methods
            .as_ref()
            .map(|methods| methods.iter().any(|name| name == method_name))
    }

    fn with_state(&self, state: Support) -> Vec<Method> {
        self.methods()
            .filter(|(_, support)| *support == state)
            .map(|(method, _)| method)
            .collect()
    }
}

impl Client {
    /// `ping` plus a capability probe with default options: two requests,
    /// `ping` and one with a method name no herdr has. Neither can change
    /// anything.
    pub async fn probe(&self) -> Result<Capabilities> {
        self.probe_with(ProbeOptions::default()).await
    }

    /// `ping` plus a capability probe. Fails only when `ping` fails.
    pub async fn probe_with(&self, options: ProbeOptions) -> Result<Capabilities> {
        let Pong {
            version,
            protocol,
            capabilities,
        } = self.ping().await?;
        let mut out = Capabilities {
            version,
            protocol,
            server: capabilities,
            source: ProbeSource::PingOnly,
            server_methods: None,
            methods: Method::ALL
                .iter()
                .map(|method| (*method, Support::Unknown))
                .collect(),
        };
        out.methods.insert(Method::Ping, Support::Supported);

        if let Some(listed) = self.probe_method_listing().await? {
            for method in Method::ALL {
                let state = if listed.iter().any(|name| name == method.as_str()) {
                    Support::Supported
                } else {
                    Support::Unsupported
                };
                out.methods.insert(*method, state);
            }
            out.server_methods = Some(listed);
            out.source = ProbeSource::MethodListing;
            return Ok(out);
        }

        if options.per_method_fallback {
            self.probe_per_method(&mut out).await?;
        }
        Ok(out)
    }

    /// The fallback: one undecodable request per read-only method, judged
    /// against how this server rejects a made-up method and a known one.
    /// Mutating methods are left `Unknown`: their names are never sent.
    async fn probe_per_method(&self, out: &mut Capabilities) -> Result<()> {
        let unknown_reference = self.rejection(PROBE_METHOD).await?;
        let known_reference = self.rejection(Method::Ping.as_str()).await?;
        let (Some(unknown_reference), Some(known_reference)) = (unknown_reference, known_reference)
        else {
            return Ok(());
        };
        if unknown_reference == known_reference {
            // Unknown methods and bad params are rejected alike.
            return Ok(());
        }
        out.source = ProbeSource::PerMethod;
        for method in Method::ALL {
            if *method == Method::Ping || method.is_mutating() {
                continue;
            }
            let state = match self.rejection(method.as_str()).await? {
                Some(rejection) if rejection == unknown_reference => Support::Unsupported,
                Some(_) => Support::Supported,
                None => Support::Unknown,
            };
            out.methods.insert(*method, state);
        }
        Ok(())
    }

    /// Asks the server to list its methods. `Ok(None)` when the answer is not
    /// in the expected form.
    async fn probe_method_listing(&self) -> Result<Option<Vec<String>>> {
        match self.call_raw(PROBE_METHOD, json!({})).await {
            Err(Error::Api(error)) => Ok(parse_method_listing(&error.message)),
            // A server that accepts a made-up method tells us nothing.
            Ok(_) => Ok(None),
            Err(Error::Protocol { .. } | Error::ConnectionClosed { .. }) => Ok(None),
            Err(other) => Err(other),
        }
    }

    /// Sends `method` with params that cannot decode and returns how the
    /// server rejected it. `None` when there was no usable answer.
    async fn rejection(&self, method: &str) -> Result<Option<Rejection>> {
        // `0` cannot decode into any params struct, so the request is
        // rejected before dispatch on every server that knows the method.
        match self.call_raw(method, Value::from(0)).await {
            Err(Error::Api(error)) => Ok(Some(Rejection::Error {
                code: error.code,
                message: neutral_message(&error.message, method),
            })),
            // The server ran the method although the params were nonsense.
            Ok(_) => Ok(Some(Rejection::Accepted)),
            Err(Error::Protocol { .. } | Error::ConnectionClosed { .. }) => Ok(None),
            Err(other) => Err(other),
        }
    }
}

/// How a server answered an undecodable request.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Rejection {
    Accepted,
    Error { code: ErrorCode, message: String },
}

/// An error message with everything specific to one request removed: the
/// method name and serde_json's trailing ` at line N column M`.
fn neutral_message(message: &str, method: &str) -> String {
    let message = message.replace(method, "{method}");
    match message.rfind(" at line ") {
        Some(start)
            if message[start..]
                .trim_start_matches(" at line ")
                .split(" column ")
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())) =>
        {
            message[..start].to_owned()
        }
        _ => message,
    }
}

/// Reads the method names out of serde's unknown-variant message.
///
/// Accepts `unknown variant `x`, expected one of `a`, `b`` and the two-name
/// form `expected `a` or `b``. The list must contain `ping`, which every
/// herdr has, otherwise the text is not trusted.
pub fn parse_method_listing(message: &str) -> Option<Vec<String>> {
    let rest = message.split_once("unknown variant `")?.1;
    let rest = rest.split_once("`, expected ")?.1;
    let mut names = Vec::new();
    let mut parts = rest.split('`');
    // Text before the first backtick is "one of " or empty.
    parts.next()?;
    while let Some(name) = parts.next() {
        names.push(name.to_owned());
        // Separator between names: ", " or " or "; anything else ends the list.
        match parts.next() {
            Some(separator) if matches!(separator.trim(), "," | "or") => continue,
            _ => break,
        }
    }
    if names.iter().any(|name| name == "ping") {
        Some(names)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_serde_listing() {
        let message = "invalid request: unknown variant `herdr_client.capability_probe`, expected one of `ping`, `server.stop`, `tab.move`";
        assert_eq!(
            parse_method_listing(message).unwrap(),
            vec!["ping", "server.stop", "tab.move"]
        );
    }

    #[test]
    fn parses_listing_with_position_suffix() {
        let message = "invalid request: unknown variant `x`, expected one of `ping`, `tab.move` at line 1 column 40";
        assert_eq!(
            parse_method_listing(message).unwrap(),
            vec!["ping", "tab.move"]
        );
    }

    #[test]
    fn parses_two_name_form() {
        let message = "unknown variant `x`, expected `ping` or `tab.move`";
        assert_eq!(
            parse_method_listing(message).unwrap(),
            vec!["ping", "tab.move"]
        );
    }

    #[test]
    fn rejects_listing_without_ping() {
        assert!(parse_method_listing("unknown variant `x`, expected one of `a`, `b`").is_none());
        assert!(parse_method_listing("unknown method: x").is_none());
        assert!(parse_method_listing("").is_none());
    }

    #[test]
    fn neutral_message_drops_method_name_and_position() {
        let a = neutral_message(
            "invalid request: unknown variant `tab.move`, expected one of `ping` at line 1 column 41",
            "tab.move",
        );
        let b = neutral_message(
            "invalid request: unknown variant `pane.teleport`, expected one of `ping` at line 1 column 46",
            "pane.teleport",
        );
        assert_eq!(a, b);
        assert_eq!(
            a,
            "invalid request: unknown variant `{method}`, expected one of `ping`"
        );
        // Text that only looks like a position is kept.
        assert_eq!(
            neutral_message("stopped at line break", "x"),
            "stopped at line break"
        );
    }
}

//! The event stream of one `events.subscribe` connection, and a subscriber
//! that reconnects.
//!
//! herdr's rules (docs `socket-api.mdx`, "Event subscriptions";
//! `src/api/server.rs:914-994`, `src/api/subscriptions.rs:326-340`,
//! `src/api/event_hub.rs:19`):
//!
//! * the first line acknowledges the subscription, later lines are events;
//! * history is not replayed: a subscription starts at the moment it is
//!   accepted;
//! * herdr keeps the last 512 events for all subscribers. A subscriber that
//!   falls behind gets an error line with the ORIGINAL request id and code
//!   `events_lost`, and then the connection is closed;
//! * after `events_lost` or any disconnect the cached state is stale:
//!   subscribe again, then read `session.snapshot`.

use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::Instant;

use crate::client::Client;
use crate::error::{Error, ErrorCode, Result};
use crate::events::{Event, Subscription};
use crate::wire::{self, Line};

const METHOD: &str = "events.subscribe";

/// Events pushed on one subscription connection.
///
/// Dropping the stream closes the connection, which ends the subscription on
/// the server.
#[derive(Debug)]
pub struct EventStream {
    reader: BufReader<UnixStream>,
    request_id: String,
    max_line_bytes: usize,
    pending: Vec<u8>,
    finished: bool,
}

impl EventStream {
    pub(crate) fn new(
        reader: BufReader<UnixStream>,
        request_id: String,
        max_line_bytes: usize,
    ) -> Self {
        Self {
            reader,
            request_id,
            max_line_bytes,
            pending: Vec::new(),
            finished: false,
        }
    }

    /// Id of the `events.subscribe` request; herdr repeats it in `events_lost`.
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// True once the stream has ended (error line or closed connection).
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Waits for the next event.
    ///
    /// Ends with an error:
    /// * [`Error::Api`] with [`ErrorCode::EventsLost`] (see
    ///   [`Error::is_events_lost`]) or another herdr error line,
    /// * [`Error::ConnectionClosed`] when herdr closed the connection,
    /// * [`Error::Io`].
    ///
    /// After one of these the stream is finished and keeps returning
    /// `ConnectionClosed`. An [`Error::Protocol`] (a line that is neither an
    /// event nor an error: not JSON, not valid UTF-8, an unknown shape) does
    /// NOT end the stream; calling again continues with the next line.
    ///
    /// Cancel safe: a partially received line is kept for the next call.
    pub async fn next_event(&mut self) -> Result<Event> {
        loop {
            if self.finished {
                return Err(closed());
            }
            let bytes = match self.read_line().await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    self.finished = true;
                    return Err(closed());
                }
                Err(error) => {
                    self.finished = true;
                    return Err(error);
                }
            };
            // The line was read whole, so a line that is not text is skipped
            // like any other bad line and the stream stays usable.
            let line = String::from_utf8(bytes).map_err(|_| Error::Protocol {
                method: METHOD.to_owned(),
                detail: "line is not valid UTF-8".to_owned(),
            })?;
            if line.trim().is_empty() {
                continue;
            }
            match wire::decode_line(METHOD, &line)? {
                Line::Event(event) => return Ok(event),
                Line::Failure { code, message, .. } => {
                    self.finished = true;
                    return Err(wire::api_error(METHOD, code, message));
                }
                // A second acknowledgement would be harmless; skip it.
                Line::Success { .. } => continue,
            }
        }
    }

    /// One line including its newline, as bytes. `None` at end of stream.
    async fn read_line(&mut self) -> Result<Option<Vec<u8>>> {
        let io = |source| Error::Io {
            method: METHOD.to_owned(),
            source,
        };
        loop {
            let available = self.reader.fill_buf().await.map_err(io)?;
            if available.is_empty() {
                if self.pending.is_empty() {
                    return Ok(None);
                }
                // The connection ended in the middle of a line.
                self.pending.clear();
                return Ok(None);
            }
            let (chunk, done) = match available.iter().position(|byte| *byte == b'\n') {
                Some(end) => (&available[..=end], true),
                None => (available, false),
            };
            let used = chunk.len();
            self.pending.extend_from_slice(chunk);
            self.reader.consume(used);
            if self.pending.len() > self.max_line_bytes {
                self.pending.clear();
                return Err(Error::ResponseTooLarge {
                    method: METHOD.to_owned(),
                    limit: self.max_line_bytes,
                });
            }
            if done {
                return Ok(Some(std::mem::take(&mut self.pending)));
            }
        }
    }
}

fn closed() -> Error {
    Error::ConnectionClosed {
        method: METHOD.to_owned(),
    }
}

/// How a [`Subscriber`] spaces its attempts to subscribe.
///
/// The first subscription is attempted at once. After that, every attempt
/// that follows a failure or a lost subscription waits first: `initial_backoff`
/// to begin with, doubled each time up to `max_backoff`. The wait goes back
/// to `initial_backoff` only once a subscription has proved stable: it
/// delivered an event, or it stayed open for `stable_after`.
///
/// So a herdr that accepts a subscription and drops it right away is asked
/// again after 100 ms, 200 ms, 400 ms, ... and then every 5 s (defaults),
/// not in a tight loop.
#[derive(Debug, Clone)]
pub struct ReconnectPolicy {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    /// A subscription that stayed open this long counts as stable even when
    /// it delivered no event.
    pub stable_after: Duration,
    /// Give up after this many failed attempts to subscribe without a stable
    /// subscription in between. `None` retries forever.
    pub max_attempts: Option<u32>,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_secs(5),
            stable_after: Duration::from_secs(2),
            max_attempts: None,
        }
    }
}

/// What [`Subscriber::next`] reports.
// Signals are short-lived; boxing the event would only complicate matching.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum Signal {
    /// A subscription was (re)established. Everything cached is stale: read
    /// `session.snapshot` and probe capabilities again. `generation` counts
    /// subscriptions, starting at 1.
    Subscribed { generation: u64 },
    /// An event. Treat it as "something changed", not as a state patch.
    ///
    /// Order is only kept within one subscription entry. herdr drains the
    /// entries of a request one after the other every 100 ms and writes all
    /// matches of one entry before the next (`src/api/server.rs:963-990`),
    /// so events of different kinds do not arrive in the order they
    /// happened, and an entry listed twice delivers each event twice.
    Event(Event),
    /// The subscription ended. The next call to [`Subscriber::next`]
    /// subscribes again, after the wait [`ReconnectPolicy`] prescribes.
    Lost(Error),
}

/// A subscription that survives `events_lost`, herdr restarts and dropped
/// connections. It subscribes again by itself, spaced by [`ReconnectPolicy`]:
/// a herdr that keeps dropping the subscription is not asked in a tight
/// loop. The caller follows each [`Signal::Subscribed`] with a
/// `session.snapshot`, so the spacing also bounds those reads.
///
/// ```no_run
/// # async fn demo(client: herdr_client::Client) -> herdr_client::Result<()> {
/// use herdr_client::{Signal, Subscriber, Subscription};
/// let mut subscriber = Subscriber::new(client.clone(), Subscription::all_lifecycle());
/// loop {
///     match subscriber.next().await? {
///         Signal::Subscribed { .. } => {
///             let _state = client.session_snapshot().await?; // resync
///         }
///         Signal::Event(_event) => { /* wake up, read again */ }
///         Signal::Lost(_why) => { /* herdr is away or we fell behind */ }
///     }
/// }
/// # }
/// ```
#[derive(Debug)]
pub struct Subscriber {
    client: Client,
    subscriptions: Vec<Subscription>,
    policy: ReconnectPolicy,
    stream: Option<EventStream>,
    generation: u64,
    skipped_lines: u64,
    /// When the current subscription was established.
    subscribed_at: Option<Instant>,
    /// Whether the current subscription has delivered an event.
    delivered: bool,
    /// Failed attempts since the last stable subscription.
    failures: u32,
    /// The wait before the next attempt, `None` while nothing went wrong.
    backoff: Option<Duration>,
    /// The earliest time of the next attempt. Kept here so that a cancelled
    /// `next()` does not shorten or restart the wait.
    retry_at: Option<Instant>,
}

impl Subscriber {
    pub fn new(client: Client, subscriptions: Vec<Subscription>) -> Self {
        Self::with_policy(client, subscriptions, ReconnectPolicy::default())
    }

    pub fn with_policy(
        client: Client,
        subscriptions: Vec<Subscription>,
        policy: ReconnectPolicy,
    ) -> Self {
        Self {
            client,
            subscriptions,
            policy,
            stream: None,
            generation: 0,
            skipped_lines: 0,
            subscribed_at: None,
            delivered: false,
            failures: 0,
            backoff: None,
            retry_at: None,
        }
    }

    /// Replaces the subscription list. The current connection is dropped and
    /// the next call to [`Subscriber::next`] subscribes with the new list.
    /// A wait that is pending after a failure still applies.
    pub fn set_subscriptions(&mut self, subscriptions: Vec<Subscription>) {
        self.subscriptions = subscriptions;
        if self.stream.take().is_some() {
            self.note_stability();
        }
    }

    pub fn subscriptions(&self) -> &[Subscription] {
        &self.subscriptions
    }

    /// Whether a subscription connection is currently open.
    pub fn is_connected(&self) -> bool {
        self.stream.is_some()
    }

    /// Number of subscriptions established so far.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Lines that were neither an event nor an error and were dropped.
    pub fn skipped_lines(&self) -> u64 {
        self.skipped_lines
    }

    /// How long the next attempt to subscribe is still held back. `None`
    /// when it would be made at once, or while a subscription is open.
    pub fn retry_in(&self) -> Option<Duration> {
        self.retry_at
            .map(|at| at.saturating_duration_since(Instant::now()))
            .filter(|wait| !wait.is_zero())
    }

    /// Next signal.
    ///
    /// Returns `Err` only when subscribing cannot succeed by retrying: herdr
    /// rejected the request (for example `pane_not_found` for a per-pane
    /// entry, or an unknown subscription type on an older server), or
    /// [`ReconnectPolicy::max_attempts`] is exhausted. Calling again after an
    /// `Err` tries again, after the same wait as after any other failure.
    ///
    /// Cancel safe, including while it waits to subscribe again.
    pub async fn next(&mut self) -> Result<Signal> {
        if let Some(stream) = self.stream.as_mut() {
            loop {
                match stream.next_event().await {
                    Ok(event) => {
                        // The subscription works: forget earlier trouble.
                        self.delivered = true;
                        self.failures = 0;
                        self.backoff = None;
                        return Ok(Signal::Event(event));
                    }
                    Err(Error::Protocol { .. }) => self.skipped_lines += 1,
                    Err(error) => {
                        self.stream = None;
                        self.note_stability();
                        self.delay_next_attempt();
                        return Ok(Signal::Lost(error));
                    }
                }
            }
        }

        loop {
            if let Some(at) = self.retry_at {
                tokio::time::sleep_until(at).await;
            }
            match self
                .client
                .events_subscribe(self.subscriptions.clone())
                .await
            {
                Ok(stream) => {
                    self.stream = Some(stream);
                    self.retry_at = None;
                    self.subscribed_at = Some(Instant::now());
                    self.delivered = false;
                    self.generation += 1;
                    return Ok(Signal::Subscribed {
                        generation: self.generation,
                    });
                }
                Err(error) => {
                    self.delay_next_attempt();
                    if !is_retryable(&error) {
                        return Err(error);
                    }
                    self.failures += 1;
                    if self
                        .policy
                        .max_attempts
                        .is_some_and(|max| self.failures >= max)
                    {
                        self.failures = 0;
                        return Err(error);
                    }
                }
            }
        }
    }

    /// Called when a subscription ends: one that delivered an event or
    /// stayed open long enough clears the failure count and the backoff.
    fn note_stability(&mut self) {
        let lived = self
            .subscribed_at
            .take()
            .is_some_and(|since| since.elapsed() >= self.policy.stable_after);
        if lived || self.delivered {
            self.failures = 0;
            self.backoff = None;
        }
        self.delivered = false;
    }

    /// Schedules the next attempt after the current backoff and doubles the
    /// backoff for the attempt after that.
    fn delay_next_attempt(&mut self) {
        let wait = self
            .backoff
            .unwrap_or(self.policy.initial_backoff)
            .min(self.policy.max_backoff);
        self.retry_at = Some(Instant::now() + wait);
        self.backoff = Some((wait * 2).min(self.policy.max_backoff));
    }
}

fn is_retryable(error: &Error) -> bool {
    match error {
        Error::Connect { .. }
        | Error::Io { .. }
        | Error::ConnectionClosed { .. }
        | Error::Timeout { .. } => true,
        Error::Api(api) => matches!(
            api.code,
            ErrorCode::EventsLost | ErrorCode::ServerUnavailable
        ),
        _ => false,
    }
}

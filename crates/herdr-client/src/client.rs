//! The client: one connection per request, typed calls.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::UnixStream;

use crate::error::{Error, Result};
use crate::events::{EventsSubscribeParams, Subscription};
use crate::methods::*;
use crate::stream::EventStream;
use crate::types::*;
use crate::wire::{self, Line, MAX_REQUEST_LINE_BYTES};

/// Tunables of a [`Client`].
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Limit for connecting to the socket.
    pub connect_timeout: Duration,
    /// Limit for one request, from connect to the response line.
    pub request_timeout: Duration,
    /// Largest response or event line the client accepts.
    pub max_line_bytes: usize,
    /// Prefix of request ids (`<prefix>:<n>`); shows up in herdr's logs.
    pub id_prefix: String,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(2),
            request_timeout: Duration::from_secs(10),
            max_line_bytes: 64 * 1024 * 1024,
            id_prefix: "herdr-client".to_owned(),
        }
    }
}

/// A herdr socket client. Cheap to clone; clones share the request id counter.
///
/// The socket path is always given by the caller. The crate has no default
/// path and reads no environment variable.
#[derive(Debug, Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    socket: PathBuf,
    config: ClientConfig,
    next_id: AtomicU64,
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self::with_config(socket, ClientConfig::default())
    }

    pub fn with_config(socket: impl Into<PathBuf>, config: ClientConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                socket: socket.into(),
                config,
                next_id: AtomicU64::new(1),
            }),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.inner.socket
    }

    pub fn config(&self) -> &ClientConfig {
        &self.inner.config
    }

    pub(crate) fn next_request_id(&self) -> String {
        let n = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        format!("{}:{n}", self.inner.config.id_prefix)
    }

    /// Connects within the connect timeout, and never later than `request`
    /// (the time limit of the whole request) allows.
    pub(crate) async fn connect(&self, request: Duration) -> Result<UnixStream> {
        let limit = self.inner.config.connect_timeout.min(request);
        let connect = UnixStream::connect(&self.inner.socket);
        let source = match tokio::time::timeout(limit, connect).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(source)) => source,
            // Nothing was sent, so this is a connect failure and not an
            // `Error::Timeout`, whose outcome would be unknown.
            Err(_) => std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("no connection within {limit:?}"),
            ),
        };
        Err(Error::Connect {
            path: self.inner.socket.clone(),
            source,
        })
    }

    /// Sends one request on a fresh connection and returns its `result` object.
    ///
    /// Escape hatch for methods this crate has no typed call for.
    ///
    /// The client never repeats a request. When a call fails with an error
    /// for which [`Error::is_outcome_unknown`] is true, herdr may or may not
    /// have run it.
    pub async fn call_raw(&self, method: &str, params: Value) -> Result<Value> {
        self.call_raw_with_timeout(method, params, self.inner.config.request_timeout)
            .await
    }

    /// Like [`Client::call_raw`] with an explicit time limit.
    pub async fn call_raw_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let id = self.next_request_id();
        let request = wire::encode_request(&id, method, &params)?;
        if request.len() + 1 > MAX_REQUEST_LINE_BYTES {
            return Err(Error::RequestTooLarge {
                method: method.to_owned(),
                size: request.len() + 1,
                limit: MAX_REQUEST_LINE_BYTES,
            });
        }
        let deadline = tokio::time::Instant::now() + timeout;
        // Connecting is kept apart from the exchange: an error from here
        // means nothing was sent (`Error::Connect`), an error from the
        // exchange means the outcome is unknown.
        let mut stream = self.connect(timeout).await?;
        let exchange = async {
            write_line(&mut stream, method, &request).await?;
            // The stream stays whole until the answer is read: herdr treats a
            // half-closed peer as a disconnect and abandons server-side waits.
            let mut reader = BufReader::new(&mut stream);
            read_line(&mut reader, self.inner.config.max_line_bytes, method)
                .await?
                .ok_or_else(|| Error::ConnectionClosed {
                    method: method.to_owned(),
                })
        };
        let line = tokio::time::timeout_at(deadline, exchange)
            .await
            .map_err(|_| Error::Timeout {
                method: method.to_owned(),
                after: timeout,
            })??;
        match wire::decode_line(method, &line)? {
            Line::Success {
                id: response_id,
                result,
            } => {
                if response_id != id {
                    return Err(Error::Protocol {
                        method: method.to_owned(),
                        detail: format!(
                            "response id {response_id:?} does not match request id {id:?}"
                        ),
                    });
                }
                Ok(result)
            }
            Line::Failure { code, message, .. } => Err(wire::api_error(method, code, message)),
            Line::Event(event) => Err(Error::Protocol {
                method: method.to_owned(),
                detail: format!("event {:?} instead of a response", event.name()),
            }),
        }
    }

    async fn call<P: Serialize, R: ResultPayload>(&self, method: Method, params: &P) -> Result<R> {
        self.call_with_timeout(method, params, self.inner.config.request_timeout)
            .await
    }

    async fn call_with_timeout<P: Serialize, R: ResultPayload>(
        &self,
        method: Method,
        params: &P,
        timeout: Duration,
    ) -> Result<R> {
        debug_assert_eq!(R::TYPE, method.result_type());
        let name = method.as_str();
        let params = serde_json::to_value(params).map_err(|source| Error::Encode {
            method: name.to_owned(),
            source,
        })?;
        let result = self.call_raw_with_timeout(name, params, timeout).await?;
        wire::decode_result(name, result)
    }

    // -- server ------------------------------------------------------------

    /// `ping`: herdr version, binary protocol number, server capabilities.
    pub async fn ping(&self) -> Result<Pong> {
        self.call(Method::Ping, &Empty {}).await
    }

    /// `session.snapshot`: workspaces, tabs, panes, layouts and agents in one
    /// read. This is the authoritative state; events only say it changed.
    /// Each list is decoded row by row; [`SessionSnapshot::skipped_rows`]
    /// says how many rows were left out (0 against herdr 0.9.5).
    pub async fn session_snapshot(&self) -> Result<SessionSnapshot> {
        let result: SnapshotResult = self.call(Method::SessionSnapshot, &Empty {}).await?;
        Ok(*result.snapshot)
    }

    /// `notification.show`: a toast through the user's configured delivery.
    pub async fn notification_show(
        &self,
        params: &NotificationShowParams,
    ) -> Result<NotificationShown> {
        self.call(Method::NotificationShow, params).await
    }

    // -- listing -----------------------------------------------------------

    /// `agent.list`: every pane that hosts an agent, with pane id, terminal
    /// id, agent kind, status and native session reference.
    ///
    /// Like every list call this returns [`Rows`]: a row this client cannot
    /// decode is left out and recorded in `skipped` instead of failing the
    /// call.
    pub async fn agent_list(&self) -> Result<Rows<AgentInfo>> {
        let result: AgentListResult = self.call(Method::AgentList, &Empty {}).await?;
        Ok(result.agents)
    }

    /// `agent.get`. `target` is an agent name, pane id or terminal id.
    pub async fn agent_get(&self, target: &str) -> Result<AgentInfo> {
        let params = AgentTarget {
            target: target.to_owned(),
        };
        let result: AgentInfoResult = self.call(Method::AgentGet, &params).await?;
        Ok(result.agent)
    }

    /// `workspace.list`.
    pub async fn workspace_list(&self) -> Result<Rows<WorkspaceInfo>> {
        let result: WorkspaceListResult = self.call(Method::WorkspaceList, &Empty {}).await?;
        Ok(result.workspaces)
    }

    /// `tab.list`, optionally for one workspace.
    pub async fn tab_list(&self, workspace_id: Option<&str>) -> Result<Rows<TabInfo>> {
        let params = TabListParams {
            workspace_id: workspace_id.map(str::to_owned),
        };
        let result: TabListResult = self.call(Method::TabList, &params).await?;
        Ok(result.tabs)
    }

    /// `tab.get`.
    pub async fn tab_get(&self, tab_id: &str) -> Result<TabInfo> {
        let params = TabTarget {
            tab_id: tab_id.to_owned(),
        };
        let result: TabInfoResult = self.call(Method::TabGet, &params).await?;
        Ok(result.tab)
    }

    /// `pane.list`, optionally for one workspace.
    pub async fn pane_list(&self, workspace_id: Option<&str>) -> Result<Rows<PaneInfo>> {
        let params = PaneListParams {
            workspace_id: workspace_id.map(str::to_owned),
        };
        let result: PaneListResult = self.call(Method::PaneList, &params).await?;
        Ok(result.panes)
    }

    /// `pane.get`.
    pub async fn pane_get(&self, pane_id: &str) -> Result<PaneInfo> {
        let params = PaneTarget {
            pane_id: pane_id.to_owned(),
        };
        let result: PaneInfoResult = self.call(Method::PaneGet, &params).await?;
        Ok(result.pane)
    }

    /// `pane.read`: screen text of a pane.
    pub async fn pane_read(&self, params: &PaneReadParams) -> Result<PaneReadResult> {
        let result: PaneReadOutcome = self.call(Method::PaneRead, params).await?;
        Ok(result.read)
    }

    /// `pane.layout`: geometry of the tab that holds the pane.
    pub async fn pane_layout(&self, pane_id: Option<&str>) -> Result<PaneLayoutSnapshot> {
        let params = PaneLayoutParams {
            pane_id: pane_id.map(str::to_owned),
        };
        let result: PaneLayoutResult = self.call(Method::PaneLayout, &params).await?;
        Ok(result.layout)
    }

    /// `pane.process_info`: the pane's shell pid, its foreground process
    /// group and that group's processes with their argv.
    ///
    /// Use it to check that a pane runs a shell before `agent.start`
    /// ([`PaneProcessInfo::foreground_is_shell`]) and to compare the argv
    /// herdr typed with the one asked for afterwards
    /// ([`PaneProcessInfo::foreground_group_leader`]). A pane whose saved
    /// directory is gone (`restore_error`) has no terminal and answers
    /// `pane_not_found`.
    pub async fn pane_process_info(&self, pane_id: &str) -> Result<PaneProcessInfo> {
        let params = PaneProcessInfoParams {
            pane_id: Some(pane_id.to_owned()),
        };
        let result: PaneProcessInfoResult = self.call(Method::PaneProcessInfo, &params).await?;
        Ok(result.process_info)
    }

    /// `layout.export`: the split tree of a tab, needed to address a split in
    /// [`Client::layout_set_split_ratio`].
    pub async fn layout_export(&self, params: &LayoutExportParams) -> Result<LayoutDescription> {
        let result: LayoutExportResult = self.call(Method::LayoutExport, params).await?;
        Ok(result.layout)
    }

    // -- workspaces --------------------------------------------------------

    /// `workspace.create`: a new workspace with one tab and one pane. The
    /// result names all three; `root_pane` is the pane to start an agent in.
    ///
    /// Not safe to repeat on an unknown outcome: a second call creates a
    /// second workspace.
    pub async fn workspace_create(
        &self,
        params: &WorkspaceCreateParams,
    ) -> Result<WorkspaceCreated> {
        self.call(Method::WorkspaceCreate, params).await
    }

    // -- tabs --------------------------------------------------------------

    /// `tab.create`: a new tab with one pane.
    pub async fn tab_create(&self, params: &TabCreateParams) -> Result<TabCreated> {
        self.call(Method::TabCreate, params).await
    }

    /// `tab.rename`.
    pub async fn tab_rename(&self, tab_id: &str, label: &str) -> Result<TabInfo> {
        let params = TabRenameParams {
            tab_id: tab_id.to_owned(),
            label: label.to_owned(),
        };
        let result: TabInfoResult = self.call(Method::TabRename, &params).await?;
        Ok(result.tab)
    }

    /// `tab.move`: returns the workspace's tabs in their new order. See
    /// [`TabMoveParams`] for the meaning of `insert_index`.
    pub async fn tab_move(&self, tab_id: &str, insert_index: u64) -> Result<Rows<TabInfo>> {
        let params = TabMoveParams {
            tab_id: tab_id.to_owned(),
            insert_index,
        };
        let result: TabListResult = self.call(Method::TabMove, &params).await?;
        Ok(result.tabs)
    }

    /// `tab.close`: closes the tab and every pane in it. Closing the last tab
    /// of a workspace closes the workspace.
    pub async fn tab_close(&self, tab_id: &str) -> Result<()> {
        let params = TabTarget {
            tab_id: tab_id.to_owned(),
        };
        self.call::<_, OkResult>(Method::TabClose, &params).await?;
        Ok(())
    }

    // -- panes and layout --------------------------------------------------

    /// `pane.split`: returns the new pane.
    pub async fn pane_split(&self, params: &PaneSplitParams) -> Result<PaneInfo> {
        let result: PaneInfoResult = self.call(Method::PaneSplit, params).await?;
        Ok(result.pane)
    }

    /// `pane.swap`: swaps two panes of one tab; processes keep running.
    pub async fn pane_swap(&self, params: &PaneSwapParams) -> Result<PaneSwapResult> {
        let result: PaneSwapOutcome = self.call(Method::PaneSwap, params).await?;
        Ok(result.swap)
    }

    /// `pane.move`: moves a running pane to another tab, a new tab or a new
    /// workspace.
    pub async fn pane_move(&self, params: &PaneMoveParams) -> Result<PaneMoveResult> {
        let result: PaneMoveOutcome = self.call(Method::PaneMove, params).await?;
        Ok(result.move_result)
    }

    /// `pane.resize`: nudges the nearest split in a direction.
    pub async fn pane_resize(&self, params: &PaneResizeParams) -> Result<PaneResizeResult> {
        let result: PaneResizeOutcome = self.call(Method::PaneResize, params).await?;
        Ok(result.resize)
    }

    /// `pane.rename`: sets or clears (`None`) the manual pane label.
    pub async fn pane_rename(&self, pane_id: &str, label: Option<&str>) -> Result<PaneInfo> {
        let params = PaneRenameParams {
            pane_id: pane_id.to_owned(),
            label: label.map(str::to_owned),
        };
        let result: PaneInfoResult = self.call(Method::PaneRename, &params).await?;
        Ok(result.pane)
    }

    /// `pane.close`. Closing the last pane of a workspace closes the workspace.
    pub async fn pane_close(&self, pane_id: &str) -> Result<()> {
        let params = PaneTarget {
            pane_id: pane_id.to_owned(),
        };
        self.call::<_, OkResult>(Method::PaneClose, &params).await?;
        Ok(())
    }

    /// `pane.focus`: makes the pane the focused one of its tab, the tab the active one of its
    /// workspace, and the workspace the focused one. herdr turns a `done` agent in that pane
    /// `idle`. Returns the pane as it is after the focus.
    pub async fn pane_focus(&self, pane_id: &str) -> Result<PaneInfo> {
        let params = PaneTarget {
            pane_id: pane_id.to_owned(),
        };
        let result: PaneInfoResult = self.call(Method::PaneFocus, &params).await?;
        Ok(result.pane)
    }

    /// `layout.set_split_ratio`: sets the ratio of one existing split.
    pub async fn layout_set_split_ratio(
        &self,
        params: &LayoutSetSplitRatioParams,
    ) -> Result<LayoutDescription> {
        let result: LayoutSplitRatioSet = self.call(Method::LayoutSetSplitRatio, params).await?;
        Ok(result.layout)
    }

    // -- input -------------------------------------------------------------

    /// `pane.send_text`: types text into a pane exactly as given (no Enter).
    /// Success means the bytes were queued, not that anything ran.
    ///
    /// Not safe to repeat: when this fails with an error for which
    /// [`Error::is_outcome_unknown`] is true, the text may already be in the
    /// pane. Read the pane before sending it again. The same holds for
    /// [`Client::pane_send_keys`], [`Client::pane_send_input`] and
    /// [`Client::agent_prompt`].
    pub async fn pane_send_text(&self, pane_id: &str, text: &str) -> Result<()> {
        let params = PaneSendTextParams {
            pane_id: pane_id.to_owned(),
            text: text.to_owned(),
        };
        self.call::<_, OkResult>(Method::PaneSendText, &params)
            .await?;
        Ok(())
    }

    /// `pane.send_keys`: key combos such as `enter`, `esc`, `ctrl+c`.
    pub async fn pane_send_keys(&self, pane_id: &str, keys: &[&str]) -> Result<()> {
        let params = PaneSendKeysParams {
            pane_id: pane_id.to_owned(),
            keys: keys.iter().map(|key| (*key).to_owned()).collect(),
        };
        self.call::<_, OkResult>(Method::PaneSendKeys, &params)
            .await?;
        Ok(())
    }

    /// `pane.send_input`: text followed by keys as one submission.
    pub async fn pane_send_input(&self, params: &PaneSendInputParams) -> Result<()> {
        self.call::<_, OkResult>(Method::PaneSendInput, params)
            .await?;
        Ok(())
    }

    // -- agents ------------------------------------------------------------

    /// `agent.start`: types the agent's launch command into an idle pane.
    /// Returns at once; the agent is `launch_pending` until herdr detects it.
    pub async fn agent_start(&self, params: &AgentStartParams) -> Result<AgentStarted> {
        self.call(Method::AgentStart, params).await
    }

    /// `agent.prompt`: types a prompt into an agent and submits it.
    ///
    /// With `wait`, herdr answers only when the agent reaches one of the
    /// `until` statuses; the client then allows `wait.timeout_ms` plus a
    /// margin. Without `wait.timeout_ms` the normal request timeout applies.
    pub async fn agent_prompt(&self, params: &AgentPromptParams) -> Result<AgentInfo> {
        let base = self.inner.config.request_timeout;
        let timeout = match params.wait.as_ref().and_then(|wait| wait.timeout_ms) {
            Some(ms) => base.max(Duration::from_millis(ms) + Duration::from_secs(10)),
            None => base,
        };
        self.agent_prompt_with_timeout(params, timeout).await
    }

    /// [`Client::agent_prompt`] with an explicit client-side time limit.
    pub async fn agent_prompt_with_timeout(
        &self,
        params: &AgentPromptParams,
        timeout: Duration,
    ) -> Result<AgentInfo> {
        let result: AgentPrompted = self
            .call_with_timeout(Method::AgentPrompt, params, timeout)
            .await?;
        Ok(result.agent)
    }

    /// `agent.rename`: gives an agent a new name, or with `name: None` takes
    /// its name away. herdr refuses a name another agent holds
    /// (`agent_name_taken`).
    pub async fn agent_rename(&self, params: &AgentRenameParams) -> Result<AgentInfo> {
        let result: AgentInfoResult = self.call(Method::AgentRename, params).await?;
        Ok(result.agent)
    }

    /// `pane.report_agent_session`: records the agent's native session
    /// reference for a pane.
    pub async fn pane_report_agent_session(
        &self,
        params: &PaneReportAgentSessionParams,
    ) -> Result<()> {
        self.call::<_, OkResult>(Method::PaneReportAgentSession, params)
            .await?;
        Ok(())
    }

    /// `pane.report_metadata`: display-only title, labels and tokens.
    pub async fn pane_report_metadata(&self, params: &PaneReportMetadataParams) -> Result<()> {
        self.call::<_, OkResult>(Method::PaneReportMetadata, params)
            .await?;
        Ok(())
    }

    // -- events ------------------------------------------------------------

    /// `events.subscribe`: opens a dedicated connection and returns the event
    /// stream once herdr acknowledged the subscription.
    ///
    /// herdr rejects the whole request if any per-pane entry names a pane
    /// that does not exist.
    pub async fn events_subscribe(&self, subscriptions: Vec<Subscription>) -> Result<EventStream> {
        let method = Method::EventsSubscribe.as_str();
        let id = self.next_request_id();
        let params = EventsSubscribeParams { subscriptions };
        let request = wire::encode_request(&id, method, &params)?;
        let timeout = self.inner.config.request_timeout;
        let max = self.inner.config.max_line_bytes;
        let deadline = tokio::time::Instant::now() + timeout;
        let mut stream = self.connect(timeout).await?;
        let open = async {
            write_line(&mut stream, method, &request).await?;
            let mut reader = BufReader::new(stream);
            let line = read_line(&mut reader, max, method).await?.ok_or_else(|| {
                Error::ConnectionClosed {
                    method: method.to_owned(),
                }
            })?;
            Ok::<_, Error>((reader, line))
        };
        let (reader, line) = tokio::time::timeout_at(deadline, open)
            .await
            .map_err(|_| Error::Timeout {
                method: method.to_owned(),
                after: timeout,
            })??;
        match wire::decode_line(method, &line)? {
            Line::Success { result, .. } => {
                wire::decode_result::<SubscriptionStarted>(method, result)?;
                Ok(EventStream::new(reader, id, max))
            }
            Line::Failure { code, message, .. } => Err(wire::api_error(method, code, message)),
            Line::Event(event) => Err(Error::Protocol {
                method: method.to_owned(),
                detail: format!(
                    "event {:?} before the subscription was acknowledged",
                    event.name()
                ),
            }),
        }
    }
}

/// Writes a request line and its newline with ONE write.
///
/// herdr reads the request a byte at a time from a non-blocking socket and
/// sleeps 100 ms whenever no byte is there yet (`src/api/server.rs:748-777`,
/// `src/ipc.rs:180-196`). A newline that arrives in a second write, after
/// herdr has consumed the body, would cost such a 100 ms step.
pub(crate) async fn write_line<W>(stream: &mut W, method: &str, line: &str) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let io = |source| Error::Io {
        method: method.to_owned(),
        source,
    };
    let mut bytes = Vec::with_capacity(line.len() + 1);
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    stream.write_all(&bytes).await.map_err(io)?;
    stream.flush().await.map_err(io)
}

/// Reads one line of at most `limit` bytes. `None` means end of stream.
pub(crate) async fn read_line<R>(
    reader: &mut R,
    limit: usize,
    method: &str,
) -> Result<Option<String>>
where
    R: AsyncBufRead + Unpin,
{
    let mut buffer = Vec::new();
    let read = reader
        .take(limit as u64 + 1)
        .read_until(b'\n', &mut buffer)
        .await
        .map_err(|source| Error::Io {
            method: method.to_owned(),
            source,
        })?;
    if read == 0 {
        return Ok(None);
    }
    if buffer.len() > limit && buffer.last() != Some(&b'\n') {
        return Err(Error::ResponseTooLarge {
            method: method.to_owned(),
            limit,
        });
    }
    String::from_utf8(buffer)
        .map(Some)
        .map_err(|_| Error::Protocol {
            method: method.to_owned(),
            detail: "line is not valid UTF-8".to_owned(),
        })
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use super::*;

    /// Records every write call it receives.
    #[derive(Default)]
    struct Recorder {
        writes: Vec<Vec<u8>>,
    }

    impl AsyncWrite for Recorder {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            self.writes.push(buf.to_vec());
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn a_request_line_and_its_newline_leave_in_one_write() {
        // herdr sleeps 100 ms when it has consumed the body and the newline
        // is not there yet, so the two must not be separate writes.
        let line = wire::encode_request("req:1", "ping", &Empty {}).unwrap();
        let mut recorder = Recorder::default();
        write_line(&mut recorder, "ping", &line).await.unwrap();
        assert_eq!(recorder.writes.len(), 1, "{:?}", recorder.writes);
        assert_eq!(recorder.writes[0], format!("{line}\n").into_bytes());
    }
}

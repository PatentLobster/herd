//! Live terminal streams: herdr's `terminal session observe` and `terminal session control`.
//!
//! herdr serves these on its client socket, not on the JSON API socket: the socket next to
//! the API socket whose name has `-client` before `.sock` (`herdr.sock` →
//! `herdr-client.sock`, herdr's `src/server/socket_paths.rs`). That socket speaks herdr's
//! binary client protocol (`src/protocol/wire.rs`): every message is a little-endian `u32`
//! length and a bincode 2 payload (standard config: variable-length integers, an enum as its
//! variant index). The client says `TerminalHello` with the protocol version, herdr answers
//! `Welcome`, and the client asks for `ObserveTerminal` or `ControlTerminal`. From then on
//! herdr sends `Terminal` frames (ANSI bytes that redraw the screen at the size the client
//! asked for) and ends with `ServerShutdown` and a reason. A controller sends `Input` (bytes
//! for the pane) and `Detach` to let go.
//!
//! This is herdr's same-install protocol: herdr accepts only its own [`PROTOCOL_VERSION`]
//! and refuses any other with a reason, which [`Error::TerminalRefused`] carries. Both
//! message enums keep their variant order frozen (endpoint generation 1), and this module
//! reads only `Welcome`, `Terminal` and `ServerShutdown` and skips the rest by their length.
//!
//! What herdr does, as herdr 0.9.5 does it:
//!
//! - An observer gets a full frame of the screen first, then the cells that changed. A
//!   frame never scrolls, so there is no scrollback in the stream.
//! - Any number of observers may watch a terminal. Only one controller may: a second one is
//!   refused unless it asks to take over, and then the first gets
//!   `ServerShutdown("terminal attach taken over")`.
//! - A controller sets the terminal's size to its own while it holds it.
//! - A target herdr can't find ends the stream at once with a reason.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;

use crate::error::{Error, Result};
use crate::Client;

/// herdr 0.9.5's client protocol version (`PROTOCOL_VERSION`, `src/protocol/wire.rs`).
pub const PROTOCOL_VERSION: u32 = 22;

/// The largest message herdr sends a terminal client (`MAX_GRAPHICS_FRAME_SIZE`).
pub const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;

/// The name a read-only stream goes by in errors and in the fake's request log.
pub const OBSERVE: &str = "terminal.session.observe";
/// The name a writable stream goes by in errors and in the fake's request log.
pub const CONTROL: &str = "terminal.session.control";

/// The size, in cells, a terminal client draws at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

/// One frame of a terminal stream: ANSI bytes to write to a terminal of `cols` by `rows`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalFrame {
    /// Counts up from 1 per connection.
    pub seq: u64,
    pub cols: u16,
    pub rows: u16,
    /// The bytes redraw the whole screen, not only what changed.
    pub full: bool,
    pub bytes: Vec<u8>,
}

/// What a terminal stream says next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    Frame(TerminalFrame),
    /// herdr ended the stream, with its reason when it gave one: the target is gone or
    /// unknown, another controller took over, the controller let go (`detached`), or herdr
    /// is stopping. Nothing follows.
    Closed(Option<String>),
}

/// The socket herdr serves terminal streams on, next to its API socket `api`: the same
/// folder, with `-client` added to the name (`herdr.sock` → `herdr-client.sock`).
pub fn client_socket_path(api: &Path) -> PathBuf {
    let stem = api.file_stem().and_then(|s| s.to_str()).unwrap_or("herdr");
    api.parent()
        .unwrap_or_else(|| Path::new(""))
        .join(format!("{stem}-client.sock"))
}

/// The reading side of a terminal stream.
#[derive(Debug)]
pub struct TerminalStream {
    method: &'static str,
    read: OwnedReadHalf,
    /// An observer's write half, kept open as long as the stream: dropping a write half
    /// shuts its side of the socket, and herdr takes that as the client leaving.
    _write: Option<OwnedWriteHalf>,
    closed: bool,
}

/// The writing side of a controller.
#[derive(Debug)]
pub struct TerminalInput {
    write: OwnedWriteHalf,
}

/// A writable terminal stream: frames in, input out. [`TerminalControl::into_split`] gives
/// the two sides to two tasks.
#[derive(Debug)]
pub struct TerminalControl {
    pub stream: TerminalStream,
    pub input: TerminalInput,
}

impl TerminalControl {
    pub fn into_split(self) -> (TerminalStream, TerminalInput) {
        (self.stream, self.input)
    }
}

impl TerminalStream {
    /// The next frame, or the end of the stream. After [`TerminalEvent::Closed`] every call
    /// answers `Closed(None)`.
    pub async fn next(&mut self) -> Result<TerminalEvent> {
        if self.closed {
            return Ok(TerminalEvent::Closed(None));
        }
        loop {
            let Some(payload) = read_message(&mut self.read, self.method).await? else {
                self.closed = true;
                return Ok(TerminalEvent::Closed(None));
            };
            match decode_server(&payload, self.method)? {
                Server::Frame(frame) => return Ok(TerminalEvent::Frame(frame)),
                Server::Shutdown(reason) => {
                    self.closed = true;
                    return Ok(TerminalEvent::Closed(reason));
                }
                // A second welcome, mouse capture, the keyboard protocol, a bell, a title: none
                // of them is part of the picture.
                Server::Welcome { .. } | Server::Other => {}
            }
        }
    }
}

impl TerminalInput {
    /// Sends `bytes` to the pane, as typed. Not safe to repeat after an error: herdr may
    /// have typed them.
    pub async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        let mut m = Vec::with_capacity(bytes.len() + 6);
        put_uint(&mut m, 1); // Input
        put_bytes(&mut m, bytes);
        write_message(&mut self.write, CONTROL, &m).await
    }

    /// Lets go of the terminal (`Detach`); herdr answers `ServerShutdown("detached")` on the
    /// stream. Dropping the input without this shuts the connection's writing side, which
    /// herdr takes as the controller leaving too.
    pub async fn release(mut self) -> Result<()> {
        let mut m = Vec::new();
        put_uint(&mut m, 4); // Detach
        write_message(&mut self.write, CONTROL, &m).await?;
        let _ = self.write.shutdown().await;
        Ok(())
    }
}

impl Client {
    /// The socket terminal streams go through: [`client_socket_path`] of this client's.
    pub fn terminal_socket_path(&self) -> PathBuf {
        client_socket_path(self.socket_path())
    }

    /// `terminal session observe`: a read-only live stream of the terminal `target` (a pane
    /// id, a terminal id or an agent name), drawn at `size`. Observers never type, resize or
    /// take anything over.
    pub async fn terminal_observe(
        &self,
        target: &str,
        size: TerminalSize,
    ) -> Result<TerminalStream> {
        let mut m = Vec::new();
        put_uint(&mut m, 7); // ObserveTerminal
        put_str(&mut m, target);
        let (read, write) = self.open_terminal(OBSERVE, size, &m).await?;
        Ok(TerminalStream {
            method: OBSERVE,
            read,
            _write: Some(write),
            closed: false,
        })
    }

    /// `terminal session control`: a writable live stream of `target`, drawn at `size`.
    /// herdr lets one controller hold a terminal; `takeover` replaces the one that holds it.
    pub async fn terminal_control(
        &self,
        target: &str,
        size: TerminalSize,
        takeover: bool,
    ) -> Result<TerminalControl> {
        let mut m = Vec::new();
        put_uint(&mut m, 8); // ControlTerminal
        put_str(&mut m, target);
        m.push(u8::from(takeover));
        let (read, write) = self.open_terminal(CONTROL, size, &m).await?;
        Ok(TerminalControl {
            stream: TerminalStream {
                method: CONTROL,
                read,
                _write: None,
                closed: false,
            },
            input: TerminalInput { write },
        })
    }

    async fn open_terminal(
        &self,
        method: &'static str,
        size: TerminalSize,
        ask: &[u8],
    ) -> Result<(OwnedReadHalf, OwnedWriteHalf)> {
        let path = self.terminal_socket_path();
        let limit = self.config().connect_timeout;
        let stream = match tokio::time::timeout(limit, UnixStream::connect(&path)).await {
            Ok(Ok(s)) => s,
            Ok(Err(source)) => return Err(Error::Connect { path, source }),
            Err(_) => {
                return Err(Error::Connect {
                    path,
                    source: std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("no connection within {limit:?}"),
                    ),
                })
            }
        };
        let (mut read, mut write) = stream.into_split();
        let handshake = async {
            write_message(&mut write, method, &hello(size)).await?;
            let Some(welcome) = read_message(&mut read, method).await? else {
                return Err(Error::ConnectionClosed {
                    method: method.to_owned(),
                });
            };
            match decode_server(&welcome, method)? {
                Server::Welcome { error: None, .. } => {}
                Server::Welcome {
                    error: Some(reason),
                    ..
                } => {
                    return Err(Error::TerminalRefused {
                        method: method.to_owned(),
                        reason,
                    })
                }
                _ => {
                    return Err(Error::Protocol {
                        method: method.to_owned(),
                        detail: "herdr did not answer the hello with a welcome".into(),
                    })
                }
            }
            write_message(&mut write, method, ask).await
        };
        let timeout = self.config().request_timeout;
        tokio::time::timeout(timeout, handshake)
            .await
            .map_err(|_| Error::Timeout {
                method: method.to_owned(),
                after: timeout,
            })??;
        Ok((read, write))
    }
}

fn hello(size: TerminalSize) -> Vec<u8> {
    let mut m = Vec::new();
    put_uint(&mut m, 0); // TerminalHello
    put_uint(&mut m, u64::from(PROTOCOL_VERSION));
    put_uint(&mut m, u64::from(size.cols.max(1)));
    put_uint(&mut m, u64::from(size.rows.max(1)));
    put_uint(&mut m, 0); // cell width in pixels: unknown
    put_uint(&mut m, 0); // cell height in pixels: unknown
    m.push(0); // no pixel mouse
    m
}

// -- bincode 2, standard config ------------------------------------------------------------

/// A variable-length unsigned integer: one byte below 251, else a marker and 2, 4 or 8
/// little-endian bytes.
pub(crate) fn put_uint(out: &mut Vec<u8>, v: u64) {
    if v < 251 {
        out.push(v as u8);
    } else if v <= u64::from(u16::MAX) {
        out.push(251);
        out.extend_from_slice(&(v as u16).to_le_bytes());
    } else if v <= u64::from(u32::MAX) {
        out.push(252);
        out.extend_from_slice(&(v as u32).to_le_bytes());
    } else {
        out.push(253);
        out.extend_from_slice(&v.to_le_bytes());
    }
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_uint(out, b.len() as u64);
    out.extend_from_slice(b);
}

pub(crate) fn put_str(out: &mut Vec<u8>, s: &str) {
    put_bytes(out, s.as_bytes());
}

#[cfg_attr(not(feature = "fake-server"), allow(dead_code))]
pub(crate) fn put_opt_str(out: &mut Vec<u8>, s: Option<&str>) {
    match s {
        None => out.push(0),
        Some(s) => {
            out.push(1);
            put_str(out, s);
        }
    }
}

/// Reads a bincode 2 payload front to back.
pub(crate) struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Self {
        Self { b, at: 0 }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let s = self.b.get(self.at..end)?;
        self.at = end;
        Some(s)
    }

    pub(crate) fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }

    pub(crate) fn uint(&mut self) -> Option<u64> {
        Some(match self.u8()? {
            251 => u64::from(u16::from_le_bytes(self.take(2)?.try_into().ok()?)),
            252 => u64::from(u32::from_le_bytes(self.take(4)?.try_into().ok()?)),
            253 => u64::from_le_bytes(self.take(8)?.try_into().ok()?),
            254 | 255 => return None,
            v => u64::from(v),
        })
    }

    pub(crate) fn bool(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    pub(crate) fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.uint()?).ok()?;
        self.take(n)
    }

    pub(crate) fn string(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }

    pub(crate) fn opt_string(&mut self) -> Option<Option<String>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.string()?)),
            _ => None,
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.at == self.b.len()
    }
}

enum Server {
    Welcome { error: Option<String> },
    Frame(TerminalFrame),
    Shutdown(Option<String>),
    Other,
}

fn decode_server(payload: &[u8], method: &str) -> Result<Server> {
    let bad = |what: &str| Error::Protocol {
        method: method.to_owned(),
        detail: format!("cannot read herdr's {what}"),
    };
    let mut r = Reader::new(payload);
    let tag = r.uint().ok_or_else(|| bad("message"))?;
    Ok(match tag {
        0 => {
            let _version = r.uint().ok_or_else(|| bad("welcome"))?;
            let _encoding = r.uint().ok_or_else(|| bad("welcome"))?;
            let error = r.opt_string().ok_or_else(|| bad("welcome"))?;
            Server::Welcome { error }
        }
        1 => {
            let mut frame = || -> Option<TerminalFrame> {
                Some(TerminalFrame {
                    seq: r.uint()?,
                    cols: u16::try_from(r.uint()?).ok()?,
                    rows: u16::try_from(r.uint()?).ok()?,
                    full: r.bool()?,
                    bytes: r.bytes()?.to_vec(),
                })
            };
            let f = frame().ok_or_else(|| bad("frame"))?;
            if !r.done() {
                return Err(bad("frame"));
            }
            Server::Frame(f)
        }
        3 => Server::Shutdown(r.opt_string().ok_or_else(|| bad("shutdown"))?),
        _ => Server::Other,
    })
}

/// One message: `None` when the peer closed cleanly before its length.
pub(crate) async fn read_message<R: AsyncReadExt + Unpin>(
    r: &mut R,
    method: &str,
) -> Result<Option<Vec<u8>>> {
    let io = |source| Error::Io {
        method: method.to_owned(),
        source,
    };
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        let n = r.read(&mut len[got..]).await.map_err(io)?;
        if n == 0 {
            return if got == 0 {
                Ok(None)
            } else {
                Err(Error::ConnectionClosed {
                    method: method.to_owned(),
                })
            };
        }
        got += n;
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_MESSAGE_BYTES {
        return Err(Error::ResponseTooLarge {
            method: method.to_owned(),
            limit: MAX_MESSAGE_BYTES,
        });
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            Error::ConnectionClosed {
                method: method.to_owned(),
            }
        } else {
            io(e)
        }
    })?;
    Ok(Some(payload))
}

pub(crate) async fn write_message<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    method: &str,
    payload: &[u8],
) -> Result<()> {
    let mut m = Vec::with_capacity(payload.len() + 4);
    m.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    m.extend_from_slice(payload);
    let write = async {
        w.write_all(&m).await?;
        w.flush().await
    };
    tokio::time::timeout(Duration::from_secs(10), write)
        .await
        .map_err(|_| Error::Timeout {
            method: method.to_owned(),
            after: Duration::from_secs(10),
        })?
        .map_err(|source| Error::Io {
            method: method.to_owned(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire bytes herdr 0.9.5's own client sends and reads, written down from a capture
    /// against a herdr started for the purpose: a mistake in the integer encoding or a
    /// variant number would make herdr drop the connection without a word.
    #[test]
    fn messages_are_herdrs_bincode() {
        assert_eq!(
            hello(TerminalSize { cols: 80, rows: 24 }),
            [0, 22, 80, 24, 0, 0, 0]
        );
        assert_eq!(
            hello(TerminalSize {
                cols: 300,
                rows: 24
            }),
            [0, 22, 251, 44, 1, 24, 0, 0, 0]
        );
        let mut m = Vec::new();
        put_uint(&mut m, 7);
        put_str(&mut m, "w1:p1");
        assert_eq!(m, [7, 5, b'w', b'1', b':', b'p', b'1']);
        for v in [0u64, 250, 251, 65_535, 65_536, u64::from(u32::MAX) + 1] {
            let mut b = Vec::new();
            put_uint(&mut b, v);
            assert_eq!(Reader::new(&b).uint(), Some(v), "{v}");
        }
        // A frame: Terminal(seq 1, 80x24, full, "hi").
        let f = [1, 1, 80, 24, 1, 2, b'h', b'i'];
        match decode_server(&f, OBSERVE).unwrap() {
            Server::Frame(f) => assert_eq!(
                f,
                TerminalFrame {
                    seq: 1,
                    cols: 80,
                    rows: 24,
                    full: true,
                    bytes: b"hi".to_vec()
                }
            ),
            _ => panic!("not a frame"),
        }
        // Welcome(22, TerminalAnsi, Some("no")) and ServerShutdown(Some("gone")).
        assert!(matches!(
            decode_server(&[0, 22, 1, 1, 2, b'n', b'o'], OBSERVE).unwrap(),
            Server::Welcome { error: Some(e) } if e == "no"
        ));
        assert!(matches!(
            decode_server(&[3, 1, 4, b'g', b'o', b'n', b'e'], OBSERVE).unwrap(),
            Server::Shutdown(Some(e)) if e == "gone"
        ));
        assert!(matches!(
            decode_server(&[8, 1], OBSERVE).unwrap(),
            Server::Other
        ));
        assert!(decode_server(&[1, 1, 80], OBSERVE).is_err());
    }

    #[test]
    fn the_client_socket_sits_next_to_the_api_socket() {
        assert_eq!(
            client_socket_path(Path::new("/x/y/herdr.sock")),
            Path::new("/x/y/herdr-client.sock")
        );
        assert_eq!(
            client_socket_path(Path::new("/x/custom-api")),
            Path::new("/x/custom-api-client.sock")
        );
    }
}

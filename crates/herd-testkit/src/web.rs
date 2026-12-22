//! The owner's web channel over plain HTTP/1.1 on `std::net::TcpStream` (wire.md section 11).
//!
//! Everything here blocks the calling thread: see the crate's runtime rule.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// One HTTP response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    /// The status code.
    pub status: u16,
    /// Header names lowercased, in the order received.
    pub headers: Vec<(String, String)>,
    /// The body (de-chunked).
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The first header of this name (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.as_str())
    }

    /// The body as JSON.
    pub fn json(&self) -> io::Result<Value> {
        serde_json::from_slice(&self.body)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Reads the status line and headers.
fn read_head<R: BufRead>(r: &mut R) -> io::Result<(u16, Vec<(String, String)>)> {
    let mut line = String::new();
    if r.read_line(&mut line)? == 0 {
        return Err(bad("connection closed before a status line"));
    }
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| bad(format!("bad status line {line:?}")))?;
    let mut headers = Vec::new();
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            return Err(bad("connection closed inside the headers"));
        }
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    Ok((status, headers))
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn is_chunked(headers: &[(String, String)]) -> bool {
    header(headers, "transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
}

/// Reads one chunk; `None` at the last (empty) chunk.
fn read_chunk<R: BufRead>(r: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut size = String::new();
    if r.read_line(&mut size)? == 0 {
        return Ok(None);
    }
    let n = usize::from_str_radix(size.trim().split(';').next().unwrap_or("").trim(), 16)
        .map_err(|_| bad(format!("bad chunk size {size:?}")))?;
    if n == 0 {
        let mut trailer = String::new();
        while r.read_line(&mut trailer)? > 2 {
            trailer.clear();
        }
        return Ok(None);
    }
    let mut buf = vec![0; n];
    r.read_exact(&mut buf)?;
    let mut crlf = [0u8; 2];
    r.read_exact(&mut crlf)?;
    Ok(Some(buf))
}

fn read_body<R: BufRead>(r: &mut R, headers: &[(String, String)]) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    if is_chunked(headers) {
        while let Some(chunk) = read_chunk(r)? {
            body.extend(chunk);
        }
    } else if let Some(len) = header(headers, "content-length") {
        let n: usize = len.parse().map_err(|_| bad("bad content-length"))?;
        body.resize(n, 0);
        r.read_exact(&mut body)?;
    } else {
        r.read_to_end(&mut body)?;
    }
    Ok(body)
}

fn connect(addr: SocketAddr) -> io::Result<TcpStream> {
    let s = TcpStream::connect_timeout(&addr, IO_TIMEOUT)?;
    s.set_read_timeout(Some(IO_TIMEOUT))?;
    s.set_write_timeout(Some(IO_TIMEOUT))?;
    Ok(s)
}

fn write_request(
    s: &mut TcpStream,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() || method == "POST" {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("Connection: close\r\n\r\n");
    s.write_all(req.as_bytes())?;
    s.write_all(body)?;
    s.flush()
}

/// One HTTP/1.1 request on a new connection, every header as given (`Connection: close` and
/// `Content-Length` are added). For tests of the checks on `/api/*` (wrong `Host`, missing
/// token, …).
///
/// Blocks the calling thread: see the crate's runtime rule.
pub fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<HttpResponse> {
    let mut s = connect(addr)?;
    write_request(&mut s, method, path, headers, body)?;
    let mut r = BufReader::new(s);
    let (status, headers) = read_head(&mut r)?;
    let body = read_body(&mut r, &headers)?;
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

/// The owner on the web channel: the session cookie and the write token, both from the one
/// `POST /api/session` that spends the one-time code.
///
/// Every method blocks the calling thread: see the crate's runtime rule.
#[derive(Debug)]
pub struct WebOwner {
    addr: SocketAddr,
    cookie: String,
    token: String,
    next_id: AtomicU64,
}

impl WebOwner {
    /// Signs in as the owner's browser does. The code URL is
    /// `http://127.0.0.1:<port>/auth#code=…`, as `web.open` hands it to the opener: `GET` the
    /// page without the fragment (a browser never sends it), which must answer `200` with the
    /// app; then `POST /api/session` with the code, `Origin`, `Sec-Fetch-Site: same-origin`
    /// and `application/json`, which must answer `200` with the session cookie (the
    /// `Set-Cookie` header's first pair) and the write token.
    ///
    /// Blocks the calling thread: see the crate's runtime rule.
    pub fn from_code_url(url: &str) -> io::Result<WebOwner> {
        let rest = url
            .strip_prefix("http://")
            .ok_or_else(|| bad(format!("not an http URL: {url}")))?;
        let (rest, fragment) = rest
            .split_once('#')
            .ok_or_else(|| bad(format!("no #code= fragment in {url}")))?;
        let code = fragment
            .strip_prefix("code=")
            .filter(|c| !c.is_empty())
            .ok_or_else(|| bad(format!("no #code= fragment in {url}")))?;
        let (hostport, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let addr: SocketAddr = hostport
            .parse()
            .map_err(|_| bad(format!("the URL must name 127.0.0.1:<port>: {url}")))?;
        let host = addr.to_string();
        let page = http_request(addr, "GET", path, &[("Host", &host)], b"")?;
        if page.status != 200 {
            return Err(bad(format!(
                "GET {path} answered {}: {}",
                page.status,
                String::from_utf8_lossy(&page.body)
            )));
        }
        let (cookie, token) = Self::exchange(addr, code)?;
        Ok(WebOwner {
            addr,
            cookie,
            token,
            next_id: AtomicU64::new(1),
        })
    }

    /// `POST /api/session` with a one-time code, as the page sends it: the session cookie
    /// (`name=value`) and the write token.
    ///
    /// Blocks the calling thread: see the crate's runtime rule.
    pub fn exchange(addr: SocketAddr, code: &str) -> io::Result<(String, String)> {
        let host = addr.to_string();
        let origin = format!("http://{addr}");
        let body = json!({ "code": code }).to_string();
        let resp = http_request(
            addr,
            "POST",
            "/api/session",
            &[
                ("Host", &host),
                ("Origin", &origin),
                ("Sec-Fetch-Site", "same-origin"),
                ("Content-Type", "application/json"),
            ],
            body.as_bytes(),
        )?;
        if resp.status != 200 {
            return Err(bad(format!(
                "POST /api/session answered {}: {}",
                resp.status,
                String::from_utf8_lossy(&resp.body)
            )));
        }
        let cookie = resp
            .header("set-cookie")
            .and_then(|c| c.split(';').next())
            .map(|c| c.trim().to_string())
            .filter(|c| c.contains('='))
            .ok_or_else(|| bad("no Set-Cookie in the /api/session answer"))?;
        let token = resp
            .json()?
            .get("write_token")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| bad("no write_token in the /api/session answer"))?;
        Ok((cookie, token))
    }

    /// The daemon's web address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The session cookie as `name=value`.
    pub fn cookie(&self) -> &str {
        &self.cookie
    }

    /// The write token.
    pub fn write_token(&self) -> &str {
        &self.token
    }

    /// The headers every owner request carries: `Host`, `Origin`, `Cookie`, and for writes
    /// `Content-Type` and `X-Herd-Token`.
    pub fn headers(&self, write: bool) -> Vec<(String, String)> {
        let origin = format!("http://{}", self.addr);
        let mut h = vec![
            ("Host".to_string(), self.addr.to_string()),
            ("Origin".to_string(), origin),
            ("Cookie".to_string(), self.cookie.clone()),
        ];
        if write {
            h.push(("Content-Type".to_string(), "application/json".to_string()));
            h.push(("X-Herd-Token".to_string(), self.token.clone()));
        }
        h
    }

    /// `POST /api/rpc` with one request object; returns the whole response object
    /// (`{"id","result"}` or `{"id","error"}`), or `{"http_status": …, "body": …}` when the
    /// answer is not JSON.
    ///
    /// Blocks the calling thread: see the crate's runtime rule.
    pub fn rpc(&self, method: &str, params: Value) -> Value {
        let id = format!("w{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let body = json!({"id": id, "method": method, "params": params}).to_string();
        let headers = self.headers(true);
        let h: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        match http_request(self.addr, "POST", "/api/rpc", &h, body.as_bytes()) {
            Ok(resp) => resp.json().unwrap_or_else(|_| {
                json!({"http_status": resp.status, "body": String::from_utf8_lossy(&resp.body)})
            }),
            Err(e) => json!({"io_error": e.to_string()}),
        }
    }

    /// `GET /api/events?<query>` with the cookie; the reader yields events as they arrive.
    ///
    /// Blocks the calling thread (here and in every read of the reader): see the crate's
    /// runtime rule.
    pub fn sse(&self, query: &str) -> SseReader {
        self.sse_with(query, &[])
    }

    /// As [`WebOwner::sse`], with extra headers (`Last-Event-ID`).
    pub fn sse_with(&self, query: &str, extra: &[(&str, &str)]) -> SseReader {
        let path = if query.is_empty() {
            "/api/events".to_string()
        } else {
            format!("/api/events?{query}")
        };
        self.sse_at(&path, extra)
    }

    /// `GET <path>` with the cookie, read as an event stream (`/api/term/<session>`).
    ///
    /// Blocks the calling thread: see the crate's runtime rule.
    pub fn sse_at(&self, path: &str, extra: &[(&str, &str)]) -> SseReader {
        let headers = self.headers(false);
        let mut h: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        h.push(("Accept", "text/event-stream"));
        h.extend_from_slice(extra);
        SseReader::open(self.addr, path, &h)
    }
}

/// One server-sent event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseEvent {
    /// The `id:` field (the cursor).
    pub id: Option<String>,
    /// The `event:` field (the kind, or `gap`).
    pub event: Option<String>,
    /// The `data:` lines joined with `\n`.
    pub data: String,
}

impl SseEvent {
    /// The data as JSON.
    pub fn json(&self) -> Option<Value> {
        serde_json::from_str(&self.data).ok()
    }
}

/// A reader of `GET /api/events`. Comment lines (keepalives) are counted and skipped.
///
/// Every read blocks the calling thread: see the crate's runtime rule.
pub struct SseReader {
    /// The response status.
    pub status: u16,
    /// The response headers, names lowercased.
    pub headers: Vec<(String, String)>,
    /// Comment lines seen so far.
    pub comments: usize,
    reader: Option<BufReader<TcpStream>>,
    chunked: bool,
    pending: Vec<u8>,
    /// The body when the answer was not an event stream (an error object).
    pub body: Vec<u8>,
}

impl SseReader {
    fn open(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> SseReader {
        let fail = |e: io::Error| SseReader {
            status: 0,
            headers: vec![("x-io-error".into(), e.to_string())],
            comments: 0,
            reader: None,
            chunked: false,
            pending: Vec::new(),
            body: Vec::new(),
        };
        let mut s = match connect(addr) {
            Ok(s) => s,
            Err(e) => return fail(e),
        };
        if let Err(e) = write_request(&mut s, "GET", path, headers, b"") {
            return fail(e);
        }
        let mut r = BufReader::new(s);
        let (status, headers) = match read_head(&mut r) {
            Ok(h) => h,
            Err(e) => return fail(e),
        };
        let chunked = is_chunked(&headers);
        let stream =
            header(&headers, "content-type").is_some_and(|c| c.starts_with("text/event-stream"));
        if status != 200 || !stream {
            let body = read_body(&mut r, &headers).unwrap_or_default();
            return SseReader {
                status,
                headers,
                comments: 0,
                reader: None,
                chunked,
                pending: Vec::new(),
                body,
            };
        }
        SseReader {
            status,
            headers,
            comments: 0,
            reader: Some(r),
            chunked,
            pending: Vec::new(),
            body: Vec::new(),
        }
    }

    /// The stream's connection, to close it from another thread while a read waits on it.
    pub fn connection(&self) -> Option<TcpStream> {
        self.reader.as_ref()?.get_ref().try_clone().ok()
    }

    /// Sets the read timeout of the stream (default 30 s).
    pub fn set_timeout(&mut self, d: Duration) {
        if let Some(r) = &self.reader {
            let _ = r.get_ref().set_read_timeout(Some(d));
        }
    }

    /// One line of the stream without its newline; `None` at the end or on a timeout.
    fn line(&mut self) -> Option<String> {
        loop {
            if let Some(i) = self.pending.iter().position(|b| *b == b'\n') {
                let mut l: Vec<u8> = self.pending.drain(..=i).collect();
                l.pop();
                if l.last() == Some(&b'\r') {
                    l.pop();
                }
                return Some(String::from_utf8_lossy(&l).into_owned());
            }
            let r = self.reader.as_mut()?;
            if self.chunked {
                match read_chunk(r) {
                    Ok(Some(c)) => self.pending.extend(c),
                    _ => {
                        self.reader = None;
                        return None;
                    }
                }
            } else {
                let mut buf = [0u8; 4096];
                match r.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        self.reader = None;
                        return None;
                    }
                    Ok(n) => self.pending.extend_from_slice(&buf[..n]),
                }
            }
        }
    }

    /// The next event; `None` when the stream ended or the read timed out.
    pub fn next_event(&mut self) -> Option<SseEvent> {
        let mut ev = SseEvent::default();
        let mut data: Vec<String> = Vec::new();
        let mut any = false;
        loop {
            let line = self.line()?;
            if line.is_empty() {
                if any {
                    ev.data = data.join("\n");
                    return Some(ev);
                }
                continue;
            }
            if line.starts_with(':') {
                self.comments += 1;
                continue;
            }
            let (field, value) = match line.split_once(':') {
                Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                None => (line.as_str(), ""),
            };
            any = true;
            match field {
                "id" => ev.id = Some(value.to_string()),
                "event" => ev.event = Some(value.to_string()),
                "data" => data.push(value.to_string()),
                _ => {}
            }
        }
    }
}

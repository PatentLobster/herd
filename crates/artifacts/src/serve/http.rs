//! The request line and headers, with their limits; responses; byte ranges. A request body is
//! never read: a request that announces one is refused by the handler.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct Request {
    pub method: String,
    /// The path as sent, before `?`. Not decoded.
    pub path: String,
    /// What followed `?`, not decoded.
    pub query: String,
    /// Header names in lower case, in the order sent.
    pub headers: Vec<(String, String)>,
}

impl Request {
    /// A `GET` for `target` (path and optional query) with no headers. For tests and probes.
    pub fn get(target: &str) -> Request {
        Request::new("GET", target)
    }

    pub fn new(method: &str, target: &str) -> Request {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        Request { method: method.to_string(), path: path.to_string(), query: query.to_string(), headers: Vec::new() }
    }

    pub fn header(mut self, name: &str, value: &str) -> Request {
        self.headers.push((name.to_ascii_lowercase(), value.to_string()));
        self
    }

    /// Every value sent for `name` (lower case).
    pub fn values(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect()
    }

    /// The value of `name` when it was sent exactly once.
    pub fn single(&self, name: &str) -> Option<&str> {
        match self.values(name).as_slice() {
            [one] => Some(one),
            _ => None,
        }
    }

    /// The first value of `key` in the query, percent-decoded once, `+` as a space.
    pub fn query_value(&self, key: &str) -> Option<String> {
        self.query.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k != key {
                return None;
            }
            let bytes = crate::util::percent_decode(&v.replace('+', " "))?;
            String::from_utf8(bytes).ok()
        })
    }

    /// Whether the request announces a body.
    pub fn announces_body(&self) -> bool {
        !self.values("transfer-encoding").is_empty() || self.values("content-length").iter().any(|v| v.trim() != "0")
    }
}

#[derive(Debug)]
pub enum Body {
    Empty,
    Bytes(Vec<u8>),
    /// `len` bytes of an open file from `start`. Streamed; never held in memory.
    File {
        file: File,
        start: u64,
        len: u64,
    },
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

impl Response {
    pub fn new(status: u16, headers: Vec<(String, String)>) -> Response {
        Response { status, headers, body: Body::Empty }
    }

    pub fn text(status: u16, headers: Vec<(String, String)>, body: &str) -> Response {
        Response::new(status, headers).with("Content-Type", "text/plain; charset=utf-8").bytes(body.as_bytes().to_vec())
    }

    pub fn with(mut self, name: &str, value: &str) -> Response {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn bytes(mut self, body: Vec<u8>) -> Response {
        self.body = Body::Bytes(body);
        self
    }

    /// The value of a header, any case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn body_len(&self) -> u64 {
        match &self.body {
            Body::Empty => 0,
            Body::Bytes(b) => b.len() as u64,
            Body::File { len, .. } => *len,
        }
    }

    /// The whole body in memory. For tests.
    pub fn read_body(&mut self) -> io::Result<Vec<u8>> {
        match &mut self.body {
            Body::Empty => Ok(Vec::new()),
            Body::Bytes(b) => Ok(b.clone()),
            Body::File { file, start, len } => {
                file.seek(SeekFrom::Start(*start))?;
                let mut out = Vec::new();
                file.take(*len).read_to_end(&mut out)?;
                Ok(out)
            }
        }
    }
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        416 => "Range Not Satisfiable",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// Why no request was read.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadError {
    /// The peer closed or the time ran out before a full request arrived.
    Closed,
    /// More than the limit before the end of the headers.
    TooLarge,
    /// Not an HTTP/1 request.
    Bad,
}

/// Parse a request head (everything before the blank line).
pub fn parse_head(head: &[u8]) -> Result<Request, ReadError> {
    let text = std::str::from_utf8(head).map_err(|_| ReadError::Bad)?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next().ok_or(ReadError::Bad)?.split(' ');
    let (method, target, version) = match (first.next(), first.next(), first.next(), first.next()) {
        (Some(m), Some(t), Some(v), None) => (m, t, v),
        _ => return Err(ReadError::Bad),
    };
    let method_ok = !method.is_empty() && method.len() <= 16 && method.bytes().all(|b| b.is_ascii_uppercase());
    let target_ok = target.starts_with('/') && target.bytes().all(|b| (0x21..0x7f).contains(&b));
    if !method_ok || !target_ok || !(version == "HTTP/1.1" || version == "HTTP/1.0") {
        return Err(ReadError::Bad);
    }
    let mut req = Request::new(method, target);
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':').ok_or(ReadError::Bad)?;
        let name_ok =
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.!#$%&'*+^`|~".contains(&b));
        if !name_ok || value.bytes().any(|b| b < 0x20 && b != b'\t' || b == 0x7f) {
            return Err(ReadError::Bad);
        }
        req.headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }
    Ok(req)
}

/// Read one request head from the socket: at most `limit` bytes, all of it within `within`.
pub fn read_request(stream: &mut TcpStream, limit: usize, within: Duration) -> Result<Request, ReadError> {
    let deadline = Instant::now() + within;
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            if end > limit {
                return Err(ReadError::TooLarge);
            }
            return parse_head(&buf[..end]);
        }
        if buf.len() > limit {
            return Err(ReadError::TooLarge);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return Err(ReadError::Closed);
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(ReadError::Closed),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(ReadError::Closed),
        }
    }
}

/// Write a response and nothing after it: every connection carries one request.
pub fn write_response(out: &mut impl Write, resp: &mut Response, head_only: bool) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", resp.status, reason(resp.status));
    for (k, v) in &resp.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", resp.body_len()));
    out.write_all(head.as_bytes())?;
    if !head_only {
        match &mut resp.body {
            Body::Empty => {}
            Body::Bytes(b) => out.write_all(b)?,
            Body::File { file, start, len } => {
                file.seek(SeekFrom::Start(*start))?;
                io::copy(&mut file.take(*len), out)?;
            }
        }
    }
    out.flush()
}

/// One byte range of a body of `size` bytes: `a-b`, `a-`, `-n`.
#[derive(Debug, PartialEq, Eq)]
pub enum Range {
    /// No usable `Range` header: the whole body.
    Whole,
    /// First and last byte, inclusive.
    Part(u64, u64),
    /// 416.
    Unmet,
}

pub fn range(header: Option<&str>, size: u64) -> Range {
    let Some(spec) = header.and_then(|h| h.strip_prefix("bytes=")) else {
        return Range::Whole;
    };
    let Some((a, b)) = spec.split_once('-') else {
        return Range::Whole;
    };
    let digits = |s: &str| s.bytes().all(|c| c.is_ascii_digit());
    if !digits(a) || !digits(b) || (a.is_empty() && b.is_empty()) {
        return Range::Whole;
    }
    let num = |s: &str| s.parse::<u64>().unwrap_or(u64::MAX);
    let last = size.saturating_sub(1);
    let (start, end) = if a.is_empty() {
        (size.saturating_sub(num(b)), last)
    } else {
        (num(a), if b.is_empty() { last } else { num(b).min(last) })
    };
    if size == 0 || start > end {
        Range::Unmet
    } else {
        Range::Part(start, end)
    }
}

/// The content type for a file name, from a table in the program, so two machines answer
/// the same. Text, JSON and script types carry `charset=utf-8`.
pub fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "txt" | "log" => "text/plain; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "tsv" => "text/tab-separated-values; charset=utf-8",
        "xml" => "text/xml; charset=utf-8",
        "yaml" | "yml" | "toml" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r6_byte_ranges() {
        assert_eq!(range(None, 10), Range::Whole);
        assert_eq!(range(Some("bytes=0-3"), 10), Range::Part(0, 3));
        assert_eq!(range(Some("bytes=4-"), 10), Range::Part(4, 9));
        assert_eq!(range(Some("bytes=-3"), 10), Range::Part(7, 9));
        assert_eq!(range(Some("bytes=-30"), 10), Range::Part(0, 9));
        assert_eq!(range(Some("bytes=2-99"), 10), Range::Part(2, 9));
        assert_eq!(range(Some("bytes=10-"), 10), Range::Unmet);
        assert_eq!(range(Some("bytes=5-2"), 10), Range::Unmet);
        assert_eq!(range(Some("bytes=0-"), 0), Range::Unmet);
        assert_eq!(range(Some("bytes=99999999999999999999999-"), 10), Range::Unmet);
        for ignored in ["bytes=-", "bytes=a-b", "bytes=0-1,3-4", "items=0-1", "bytes=1", "bytes= 0-1"] {
            assert_eq!(range(Some(ignored), 10), Range::Whole, "{ignored}");
        }
    }

    #[test]
    fn r4_content_types_come_from_the_table() {
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(content_type("PAGE.HTM"), "text/html; charset=utf-8");
        assert_eq!(content_type("a.b.css"), "text/css; charset=utf-8");
        assert_eq!(content_type("data.json"), "application/json; charset=utf-8");
        assert_eq!(content_type("app.js"), "text/javascript; charset=utf-8");
        assert_eq!(content_type("clip.mp4"), "video/mp4");
        assert_eq!(content_type("pic.svg"), "image/svg+xml");
        assert_eq!(content_type("noext"), "application/octet-stream");
        assert_eq!(content_type("thing.xyz"), "application/octet-stream");
    }

    #[test]
    fn request_heads() {
        let r = parse_head(b"GET /a/x/y/?check=measure&q=a+b%21 HTTP/1.1\r\nHost: localhost:1\r\nX-A:  b ").unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str()), ("GET", "/a/x/y/"));
        assert_eq!(r.query_value("check").as_deref(), Some("measure"));
        assert_eq!(r.query_value("q").as_deref(), Some("a b!"));
        assert_eq!(r.single("host"), Some("localhost:1"));
        assert_eq!(r.single("x-a"), Some("b"));
        assert!(!r.announces_body());
        for bad in [
            &b"GET / HTTP/2\r\n"[..],
            b"GET  / HTTP/1.1",
            b"get / HTTP/1.1",
            b"GET http://x/ HTTP/1.1",
            b"GET / HTTP/1.1\r\nno colon",
            b"GET /\x01 HTTP/1.1",
            b"GET / HTTP/1.1\r\nA: b\x00c",
            b"\xff\xfe",
            b"",
        ] {
            assert_eq!(parse_head(bad).unwrap_err(), ReadError::Bad, "{:?}", String::from_utf8_lossy(bad));
        }
        assert!(parse_head(b"POST / HTTP/1.1\r\nContent-Length: 3").unwrap().announces_body());
        assert!(parse_head(b"GET / HTTP/1.1\r\nTransfer-Encoding: chunked").unwrap().announces_body());
        assert!(!parse_head(b"GET / HTTP/1.1\r\nContent-Length: 0").unwrap().announces_body());
        let twice = parse_head(b"GET / HTTP/1.1\r\nHost: a\r\nHost: b").unwrap();
        assert_eq!(twice.single("host"), None);
    }
}

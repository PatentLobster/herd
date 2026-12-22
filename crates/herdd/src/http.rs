//! Loopback HTTP and SSE (wire.md section 11): the board app's files (`GET` and `HEAD` of
//! `/`, `/auth` and the board's bundle, stylesheet and fonts, [`crate::web`]), `POST /api/session` (spends a
//! one-time code for the cookie and the write token), `POST /api/rpc`, `GET /api/events`, the
//! live view of a session's terminal (`GET /api/term/<session>`, [`crate::term`]) and the
//! Library's page previews (`GET /api/thumb/<category>/<slug>`, [`crate::library::thumb`]).
//! Every request is routed by `Host` first: `127.0.0.1:<port>` is the board,
//! `localhost:<port>` is the content host ([`crate::library`]: the artifacts library answers
//! it, and no app route, cookie or token exists there), anything else is `403`. The app never
//! serves `/a/...`. No `GET` changes state.
//! Request heads are parsed with `artifacts::serve::http::parse_head`; herdd adds async
//! reading of the head (16 KiB) and a `Content-Length` body (1 MiB, no chunked bodies) and
//! SSE writing.

use std::sync::Arc;
use std::time::Duration;

use artifacts::serve::http::{parse_head, Request as HttpRequest};
use herd_protocol::{
    decode_request, format_ms, sse_event, sse_gap, ErrorBody, ErrorCode, Response, SSE_KEEPALIVE,
};
use herd_store::model::EventQuery;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::dispatch::{self, Transport};
use crate::state::{lock, Shared};
use crate::web;
use crate::wire::{self, Caller};

/// Largest request head.
pub const HEAD_LIMIT: usize = 16 * 1024;
/// Largest request body.
pub const BODY_LIMIT: usize = 1 << 20;

/// Reads one request head and its `Content-Length` body. `Ok(None)`: the peer closed.
pub async fn read_request<R: AsyncReadExt + Unpin>(
    r: &mut R,
) -> std::io::Result<Option<(HttpRequest, Vec<u8>)>> {
    let Some((req, rest)) = read_head(r).await? else {
        return Ok(None);
    };
    let body = read_body(r, &req, rest).await?;
    Ok(Some((req, body)))
}

/// Reads one request head (at most [`HEAD_LIMIT`]): the request and the bytes that followed
/// it. `Ok(None)`: the peer closed before sending anything.
pub async fn read_head<R: AsyncReadExt + Unpin>(
    r: &mut R,
) -> std::io::Result<Option<(HttpRequest, Vec<u8>)>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let end = loop {
        if let Some(i) = find(&buf, b"\r\n\r\n") {
            if i + 4 > HEAD_LIMIT {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "head too long",
                ));
            }
            break i + 4;
        }
        if buf.len() > HEAD_LIMIT {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "head too long",
            ));
        }
        let n = r.read(&mut chunk).await?;
        if n == 0 {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "head cut short",
                ))
            };
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let req = parse_head(&buf[..end])
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{e:?}")))?;
    Ok(Some((req, buf[end..].to_vec())))
}

/// Reads the `Content-Length` body of `req` (at most [`BODY_LIMIT`]; no chunked bodies),
/// starting with the bytes `rest` that came with the head.
pub async fn read_body<R: AsyncReadExt + Unpin>(
    r: &mut R,
    req: &HttpRequest,
    rest: Vec<u8>,
) -> std::io::Result<Vec<u8>> {
    let mut chunk = [0u8; 2048];
    if !req.values("transfer-encoding").is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "chunked bodies are not read",
        ));
    }
    let len: usize = match req.single("content-length") {
        Some(v) => v
            .trim()
            .parse()
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "content-length"))?,
        None => 0,
    };
    if len > BODY_LIMIT {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "body too long",
        ));
    }
    let mut body = rest;
    while body.len() < len {
        let n = r.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "body cut short",
            ));
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    Ok(body)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// W1 headers for every response.
pub fn w1_headers(content_origin: Option<&str>) -> Vec<(String, String)> {
    let frame = content_origin.unwrap_or("'none'");
    vec![
        (
            "Content-Security-Policy".into(),
            format!(
                "default-src 'self'; script-src 'self'; frame-src {frame}; object-src 'none'; \
                 base-uri 'none'; frame-ancestors 'none'"
            ),
        ),
        ("Cross-Origin-Resource-Policy".into(), "same-origin".into()),
        ("X-Content-Type-Options".into(), "nosniff".into()),
    ]
}

fn reason(status: u16) -> &'static str {
    match status {
        303 => "See Other",
        304 => "Not Modified",
        401 => "Unauthorized",
        s => artifacts::serve::http::reason(s),
    }
}

/// The status line and headers of a response whose body is `len` bytes, without the body
/// (an answer to `HEAD`).
pub fn response_head(status: u16, headers: &[(String, String)], len: usize) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status} {}\r\nContent-Length: {len}\r\nConnection: close\r\n",
        reason(status),
    );
    for (k, v) in headers {
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.into_bytes()
}

/// One complete HTTP/1.1 response.
pub fn response_bytes(status: u16, headers: &[(String, String)], body: &[u8]) -> Vec<u8> {
    let mut b = response_head(status, headers, body.len());
    b.extend_from_slice(body);
    b
}

/// Accepts on one listener. `content_only`: the `[::1]` listener, which serves the content host
/// alone (it exists so no other program can take `localhost:<port>` over IPv6); a request for
/// any other host there is refused.
pub(crate) async fn serve(shared: Arc<Shared>, listener: TcpListener, content_only: bool) {
    let mut backoff = crate::sys::AcceptBackoff::default();
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => {
                backoff.reset();
                stream
            }
            // EMFILE and friends: wait instead of spinning.
            Err(_) => {
                backoff.wait().await;
                continue;
            }
        };
        let s = shared.clone();
        tokio::spawn(async move {
            let _ = connection(s, stream, content_only).await;
        });
    }
}

struct Ctx {
    port: u16,
    w1: Vec<(String, String)>,
}

impl Ctx {
    fn json(&self, status: u16, v: &serde_json::Value, extra: &[(String, String)]) -> Vec<u8> {
        let mut h = vec![("Content-Type".to_string(), "application/json".to_string())];
        h.extend(self.w1.iter().cloned());
        h.extend(extra.iter().cloned());
        response_bytes(status, &h, v.to_string().as_bytes())
    }

    fn text(&self, status: u16, text: &str) -> Vec<u8> {
        let mut h = vec![(
            "Content-Type".to_string(),
            "text/plain; charset=utf-8".to_string(),
        )];
        h.extend(self.w1.iter().cloned());
        response_bytes(status, &h, text.as_bytes())
    }

    /// Every `400`, on either host: a head that cannot be read has no `Host` herdd can trust,
    /// so the answer always carries the content host's sandbox (`library::fallback_headers`).
    fn bad_request(&self) -> Vec<u8> {
        let mut h = crate::library::fallback_headers();
        h.push((
            "Content-Type".to_string(),
            "text/plain; charset=utf-8".to_string(),
        ));
        response_bytes(400, &h, b"bad request\n")
    }

    fn unauthorized(&self, status: u16, why: &str) -> Vec<u8> {
        let e = ErrorBody::new(ErrorCode::Unauthorized, why);
        self.json(status, &json!({"id": "", "error": e}), &[])
    }
}

fn cookie_name(shared: &Shared) -> String {
    format!("herd_{}", shared.machine)
}

fn cookie_of(shared: &Shared, req: &HttpRequest) -> Option<String> {
    let name = cookie_name(shared);
    req.values("cookie")
        .iter()
        .flat_map(|h| h.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// The write token hash of a valid session cookie.
pub(crate) fn session_token(shared: &Shared, req: &HttpRequest) -> Option<String> {
    let c = crate::web_session::hash(&cookie_of(shared, req)?);
    let now = shared.now();
    // Constant-time over the stored cookies: no early exit on the first differing byte.
    let web = lock(&shared.web);
    let mut found = None;
    for (cookie, (token, at)) in web.sessions.iter() {
        if crate::sys::ct_eq(cookie.as_bytes(), c.as_bytes()) && *at > now {
            found = Some(token.clone());
        }
    }
    found
}

async fn connection(
    shared: Arc<Shared>,
    mut stream: TcpStream,
    content_only: bool,
) -> std::io::Result<()> {
    let port = shared.web_addr().port();
    // The board may frame the content host whether or not a store is in use yet: a page
    // loaded before the first acknowledgement keeps its policy.
    let content = Some(crate::library::content_origin(port));
    let ctx = Ctx {
        port,
        w1: w1_headers(content.as_deref()),
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let read = tokio::time::timeout_at(deadline, read_head(&mut stream)).await;
    let (req, rest) = match read {
        Ok(Ok(Some(rb))) => rb,
        Ok(Ok(None)) => return Ok(()),
        _ => {
            let b = ctx.bad_request();
            return stream.write_all(&b).await;
        }
    };
    // One port, two host names. `localhost:<port>` is the content host and goes
    // to the artifacts library before any app route is looked at (it refuses a request body
    // itself, so none is read); `127.0.0.1:<port>` is the board; any other `Host` is refused
    // (a DNS-rebinding suspect).
    let host = req.single("host").map(str::to_ascii_lowercase);
    if host.as_deref() == Some(format!("localhost:{port}").as_str()) {
        return crate::library::serve(&shared, stream, req, port).await;
    }
    if content_only {
        let mut h = crate::library::fallback_headers();
        h.push((
            "Content-Type".to_string(),
            "text/plain; charset=utf-8".to_string(),
        ));
        stream
            .write_all(&response_bytes(403, &h, b"wrong Host\n"))
            .await?;
        return stream.shutdown().await;
    }
    let body = match tokio::time::timeout_at(deadline, read_body(&mut stream, &req, rest)).await {
        Ok(Ok(b)) => b,
        _ => {
            let b = ctx.bad_request();
            return stream.write_all(&b).await;
        }
    };
    let host_ok = host.as_deref() == Some(format!("127.0.0.1:{port}").as_str());
    let origin = content.as_deref();
    if !host_ok {
        let b = if req.path.starts_with("/api/") {
            ctx.unauthorized(403, "wrong Host")
        } else {
            web::refuse(403, "wrong Host\n", &[], origin)
        };
        stream.write_all(&b).await?;
        return stream.shutdown().await;
    }
    let out = match (req.method.as_str(), req.path.as_str()) {
        // The app's files, from one fixed table.
        (m @ ("GET" | "HEAD"), p) if web::find(p).is_some() => {
            let i = web::find(p).unwrap_or_default();
            web::asset(i, req.single("if-none-match"), m == "HEAD", origin)
        }
        (_, p) if web::find(p).is_some() => web::refuse(
            405,
            "method not allowed\n",
            &[("Allow", "GET, HEAD")],
            origin,
        ),
        ("POST", "/api/session") => api_session(&shared, &ctx, &req, &body),
        // The token is never handed out for the cookie alone (W4): only a one-time code buys it.
        (_, "/api/session") => {
            let e = ErrorBody::new(
                ErrorCode::Unauthorized,
                "the write token comes only from POST /api/session with a one-time code: run \
                 `herd web open`",
            );
            ctx.json(
                405,
                &json!({"id": "", "error": e}),
                &[("Allow".to_string(), "POST".to_string())],
            )
        }
        ("POST", "/api/rpc") => match check_api(&shared, &ctx, &req, true) {
            Err(resp) => resp,
            Ok(()) => rpc(&shared, &ctx, &body).await,
        },
        ("GET", "/api/events") => match check_api(&shared, &ctx, &req, false) {
            Err(resp) => resp,
            Ok(()) => return sse(&shared, &ctx, &req, stream).await,
        },
        // A live view of a session's terminal: the board's own stream, for the cookie.
        ("GET", p) if p.starts_with("/api/term/") => match check_api(&shared, &ctx, &req, false) {
            Err(resp) => resp,
            Ok(()) => {
                let session = p["/api/term/".len()..].to_string();
                return crate::term::stream(&shared, &ctx.w1, &req, &session, stream).await;
            }
        },
        // A page preview of the Library: a PNG on the board's own host, for the cookie.
        ("GET", p) if p.starts_with("/api/thumb/") => match check_api(&shared, &ctx, &req, false) {
            Err(resp) => resp,
            Ok(()) => match crate::library::thumb(&shared, &p["/api/thumb/".len()..]).await {
                Some(png) => response_bytes(200, &crate::library::thumb_headers(&ctx.w1), &png),
                None => ctx.text(404, "no picture\n"),
            },
        },
        _ => ctx.text(404, "not found\n"),
    };
    stream.write_all(&out).await?;
    stream.shutdown().await
}

/// A header that must be sent at most once (exactly once when `required`) with the value
/// `want`. A repeated header is refused, whatever its values: an ambiguous header never
/// counts as absent.
fn header_is(req: &HttpRequest, name: &str, want: &str, required: bool) -> bool {
    match req.values(name).as_slice() {
        [] => !required,
        [one] => one.trim() == want,
        _ => false,
    }
}

/// The page spends its one-time code for the session cookie and the write token.
/// `Host` must be the app's, `Origin` sent once and the app's, `Sec-Fetch-Site` (when the
/// browser sends it) `same-origin`, the body `{"code":"…"}` as `application/json`. The code
/// reaches the page in the URL fragment (`/auth#code=…`), which no browser sends to a server,
/// and the token goes only into the answer of this `POST`: a cookie that leaks to another
/// server on `127.0.0.1` never buys it (W4).
fn api_session(shared: &Shared, ctx: &Ctx, req: &HttpRequest, body: &[u8]) -> Vec<u8> {
    if req.single("host") != Some(format!("127.0.0.1:{}", ctx.port).as_str()) {
        return ctx.unauthorized(403, "wrong Host");
    }
    if !header_is(req, "sec-fetch-site", "same-origin", false) {
        return ctx.unauthorized(403, "not a same-origin request");
    }
    let origin = format!("http://127.0.0.1:{}", ctx.port);
    if !header_is(req, "origin", &origin, true) {
        return ctx.unauthorized(403, "wrong Origin");
    }
    let ct_ok = req
        .single("content-type")
        .is_some_and(|c| c.trim().starts_with("application/json"));
    if !ct_ok {
        return ctx.unauthorized(401, "Content-Type must be application/json");
    }
    let code = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("code").and_then(|c| c.as_str()).map(str::to_string));
    let Some(code) = code else {
        return ctx.unauthorized(401, "no code: run `herd web open`");
    };
    let now = shared.now();
    let valid = {
        let mut web = lock(&shared.web);
        match web.codes.remove(&code) {
            Some(at) => at > now,
            None => false,
        }
    };
    if !valid {
        return ctx.unauthorized(
            401,
            "the code is unknown, used or expired: run `herd web open`",
        );
    }
    let cookie = shared.random_hex(32);
    let token = shared.random_hex(32);
    let days = shared
        .profile()
        .profile
        .as_ref()
        .map(|p| p.web.session_days)
        .unwrap_or(7)
        .max(1) as i64;
    let expires = now + days * 86_400_000;
    // Kept by hash in memory and in `state/web-sessions.json`, so a restart keeps it.
    {
        let mut web = lock(&shared.web);
        web.sessions.insert(
            crate::web_session::hash(&cookie),
            (crate::web_session::hash(&token), expires),
        );
        crate::web_session::save_or_log(&shared.home, &web.sessions);
    }
    let set = format!(
        "{}={cookie}; HttpOnly; SameSite=Strict; Path=/",
        cookie_name(shared)
    );
    let ident = shared.store.identity();
    ctx.json(
        200,
        &json!({
            "write_token": token,
            "expires_at": format_ms(expires),
            "profile": ident.profile,
            "machine": ident.machine_id,
        }),
        &[
            ("Set-Cookie".to_string(), set),
            ("Cache-Control".to_string(), "no-store".to_string()),
            ("Referrer-Policy".to_string(), "no-referrer".to_string()),
        ],
    )
}

/// The checks on every `/api/*` request (wire.md section 11).
fn check_api(shared: &Shared, ctx: &Ctx, req: &HttpRequest, write: bool) -> Result<(), Vec<u8>> {
    if req.single("host") != Some(format!("127.0.0.1:{}", ctx.port).as_str()) {
        return Err(ctx.unauthorized(403, "wrong Host"));
    }
    let Some(token_hash) = session_token(shared, req) else {
        return Err(ctx.unauthorized(401, "no valid session cookie: run `herd web open`"));
    };
    if write {
        if req.single("origin") != Some(format!("http://127.0.0.1:{}", ctx.port).as_str()) {
            return Err(ctx.unauthorized(403, "wrong Origin"));
        }
        let ct_ok = req
            .single("content-type")
            .is_some_and(|c| c.trim().starts_with("application/json"));
        if !ct_ok {
            return Err(ctx.unauthorized(401, "Content-Type must be application/json"));
        }
        if !req.single("x-herd-token").is_some_and(|t| {
            crate::sys::ct_eq(
                crate::web_session::hash(t).as_bytes(),
                token_hash.as_bytes(),
            )
        }) {
            return Err(ctx.unauthorized(401, "missing or wrong X-Herd-Token"));
        }
    }
    Ok(())
}

async fn rpc(shared: &Arc<Shared>, ctx: &Ctx, body: &[u8]) -> Vec<u8> {
    let resp = match decode_request(body) {
        Ok(mut r) => {
            r.ctx = None;
            dispatch::handle(shared, r, Transport::Web).await
        }
        Err((id, error)) => Response::Err { id, error },
    };
    ctx.json(
        200,
        &wire::to_value(&resp),
        &[("Cache-Control".to_string(), "no-store".to_string())],
    )
}

async fn sse(
    shared: &Arc<Shared>,
    ctx: &Ctx,
    req: &HttpRequest,
    mut stream: TcpStream,
) -> std::io::Result<()> {
    let since = req
        .single("last-event-id")
        .map(str::to_string)
        .or_else(|| req.query_value("since"));
    let kinds: Vec<String> = req
        .query_value("kinds")
        .map(|k| {
            k.split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let caller = Caller::owner();
    let filter = dispatch::follow_filter(
        &caller,
        kinds,
        req.query_value("plan"),
        req.query_value("item"),
        req.query_value("session"),
        req.query_value("inbox")
            .is_some_and(|v| v == "true" || v == "1"),
    );
    let mut head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n".to_string();
    for (k, v) in &ctx.w1 {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    let mut cursor = match dispatch::stream_start(shared, since.as_deref(), None).await {
        Ok(c) => c,
        Err(e) => {
            let frame = sse_gap(&wire::to_value(&e).to_string());
            stream.write_all(frame.as_bytes()).await?;
            return stream.shutdown().await;
        }
    };
    let epoch = shared.store.identity().epoch.clone();
    let profile = shared.store.identity().profile.clone();
    loop {
        // The cookie was checked when the stream opened; the owner's events stop as soon as
        // the web session ends (its `session_days` passed, or the expiry loop removed it).
        if session_token(shared, req).is_none() {
            return stream.shutdown().await;
        }
        let q = EventQuery::after(cursor.clone())
            .limit(EventQuery::MAX_LIMIT)
            .filter(filter.clone());
        let page = match shared.store.events(q).await {
            Ok(p) => p,
            Err(e) => {
                let frame = sse_gap(&wire::to_value(&wire::store_error(e)).to_string());
                stream.write_all(frame.as_bytes()).await?;
                return stream.shutdown().await;
            }
        };
        for e in &page.events {
            let w = wire::event(e, &epoch, &profile);
            let frame = sse_event(&w.cursor, &w.kind, &wire::to_value(&w).to_string());
            stream.write_all(frame.as_bytes()).await?;
        }
        cursor = page.next.clone();
        if page.more {
            continue;
        }
        match tokio::time::timeout(
            shared.timings.sse_keepalive,
            shared.store.wait_for_events(&cursor),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                let frame = sse_gap(&wire::to_value(&wire::store_error(e)).to_string());
                stream.write_all(frame.as_bytes()).await?;
                return stream.shutdown().await;
            }
            Err(_) => stream.write_all(SSE_KEEPALIVE.as_bytes()).await?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_a_head_and_a_body_and_refuses_chunked_and_long_ones() {
        let raw = b"POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1:1\r\nContent-Length: 5\r\n\r\nhello";
        let (req, body) = read_request(&mut &raw[..]).await.unwrap().unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/api/rpc");
        assert_eq!(body, b"hello");
        let chunked = b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert!(read_request(&mut &chunked[..]).await.is_err());
        let long = format!(
            "GET / HTTP/1.1\r\nX: {}\r\n\r\n",
            "a".repeat(HEAD_LIMIT + 10)
        );
        assert!(read_request(&mut long.as_bytes()).await.is_err());
        let big = format!(
            "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            BODY_LIMIT + 1
        );
        assert!(read_request(&mut big.as_bytes()).await.is_err());
        assert!(read_request(&mut &b""[..]).await.unwrap().is_none());
    }

    #[test]
    fn every_response_carries_w1() {
        let b = response_bytes(200, &w1_headers(None), b"x");
        let s = String::from_utf8(b).unwrap();
        assert!(s.contains("Content-Security-Policy: default-src 'self'"));
        assert!(s.contains("frame-ancestors 'none'"));
        assert!(s.contains("Cross-Origin-Resource-Policy: same-origin"));
        assert!(s.contains("X-Content-Type-Options: nosniff"));
        assert!(s.ends_with("\r\n\r\nx"));
    }
}

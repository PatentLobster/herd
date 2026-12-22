//! `Handler::respond(&Request) -> Response`: every routing and header decision of the content
//! port, with no socket. The tests that prove the safety
//! rules call it directly.
//!
//! There is no route here that changes anything, and no code path to an API.

use super::http::{self, Body, Range, Request, Response};
use super::page;
use super::policy::{self, Own};
use super::watch::Watch;
use super::Options;
use crate::error::{Error, Result};
use crate::paths::{self, Opened, Want};
use crate::store::{Key, Store};
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The picture the wait route answers with: a 1 by 1 transparent GIF.
const PIXEL: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";

const MAX_PATH: usize = 4096;
/// How long `/_/check/tick` is held.
const TICK: Duration = Duration::from_millis(100);
/// Old app paths of v1 on this port.
const APP_PATHS: [&str; 4] = ["/board", "/prs", "/library", "/settings"];

pub struct Handler {
    store: Store,
    opts: Options,
    port: u16,
    watch: Watch,
    store_id: String,
    frame_hash: String,
    stop: Arc<AtomicBool>,
}

impl Handler {
    /// `port` is the port the listener really has; the `Host` check compares against it.
    pub fn new(store: &Store, opts: Options, port: u16) -> Result<Handler> {
        Ok(Handler {
            store: store.clone(),
            opts,
            port,
            watch: Watch::new().map_err(|e| Error::io("no random bytes for the reload secret", &e))?,
            store_id: store.store_id()?,
            frame_hash: page::frame_script_hash(),
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Setting this ends every held wait request.
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    /// How many bytes a request line and headers may have.
    pub fn header_limit(&self) -> usize {
        self.store.config().limits.header_bytes as usize
    }

    /// The reload token a page of `key` gets right now.
    pub fn token(&self, key: &Key) -> String {
        self.watch.token(&self.store, key)
    }

    /// The scheme, host and port of a request whose `Host` is exactly `localhost:<port>` or
    /// `127.0.0.1:<port>` (any case), sent once. Anything else is a DNS-rebinding suspect.
    fn origin(&self, req: &Request) -> Option<String> {
        let host = req.single("host")?.to_ascii_lowercase();
        let ok = host == format!("localhost:{}", self.port) || host == format!("127.0.0.1:{}", self.port);
        ok.then(|| format!("http://{host}"))
    }

    pub fn respond(&self, req: &Request) -> Response {
        let Some(origin) = self.origin(req) else {
            return Response::text(
                403,
                policy::own(None, Own::Plain),
                "forbidden: this server answers only to its own loopback address\n",
            );
        };
        let own = || policy::own(Some(&origin), Own::Plain);
        if req.method != "GET" && req.method != "HEAD" {
            return Response::text(405, own(), "method not allowed\n").with("Allow", "GET, HEAD");
        }
        if req.announces_body() {
            return Response::text(400, own(), "a request body is not accepted\n");
        }
        if !req.values("service-worker").is_empty() {
            return Response::text(403, own(), "service workers are not served\n");
        }
        let path = req.path.as_str();
        if let Some(rest) = path.strip_prefix("/a/") {
            return self.page(req, &origin, rest);
        }
        if path.len() > MAX_PATH {
            return Response::text(404, own(), "not found\n");
        }
        if let Some(rest) = path.strip_prefix("/_/wait/") {
            return self.wait(req, &origin, rest);
        }
        match path {
            "/" => self.index(req, &origin),
            "/_/id" => {
                let line = format!("artifacts {} {}\n", env!("CARGO_PKG_VERSION"), self.store_id);
                Response::text(200, own(), &line)
            }
            "/_/check/frame" => {
                let headers = policy::own(Some(&origin), Own::Frame { script_hash: &self.frame_hash });
                Response::new(200, headers)
                    .with("Content-Type", "text/html; charset=utf-8")
                    .bytes(page::frame_page().into_bytes())
            }
            "/_/check/tick" => {
                // Held for a moment on purpose: the frame page uses it to pause the browser's
                // virtual time while the framed page works (see `page::FRAME_JS`).
                std::thread::sleep(TICK);
                Response::new(200, own()).with("Content-Type", "image/gif").bytes(PIXEL.to_vec())
            }
            "/favicon.ico" => Response::new(204, own()),
            p if APP_PATHS.contains(&p) => match &self.opts.app_url {
                Some(app) => Response::new(308, own()).with("Location", &format!("{app}{p}")),
                None => Response::text(404, own(), "not found\n"),
            },
            _ => Response::text(404, own(), "not found\n"),
        }
    }

    fn page_headers(&self, origin: &str, key: Option<&Key>) -> policy::Headers {
        policy::page(&self.store.config().pages, &self.opts.frame_ancestors, origin, key)
    }

    /// `/a/<category>/<slug>/<path>`. The path is split on `/` before anything touches the
    /// disk; each part is percent-decoded once and must pass the name rules.
    fn page(&self, req: &Request, origin: &str, rest: &str) -> Response {
        let not_found = |key: Option<&Key>| Response::text(404, self.page_headers(origin, key), "not found\n");
        if req.path.len() > MAX_PATH {
            return not_found(None);
        }
        let mut raw: Vec<&str> = rest.split('/').collect();
        let slash = raw.last() == Some(&"");
        if slash {
            raw.pop();
        }
        let mut parts = Vec::with_capacity(raw.len());
        for part in raw {
            match crate::util::percent_decode(part).and_then(|b| String::from_utf8(b).ok()) {
                Some(p) => parts.push(p),
                None => return not_found(None),
            }
        }
        if parts.len() < 2 {
            return not_found(None);
        }
        let Some(key) = Key::new(&parts[0], &parts[1]) else {
            return not_found(None);
        };
        let key = Some(&key);
        if !parts[2..].iter().all(|p| paths::is_part_name(p)) {
            return not_found(key);
        }
        let Ok(Some((root, _))) = self.store.root() else {
            return not_found(key);
        };
        let names: Vec<&str> = parts.iter().map(String::as_str).collect();
        // The first two parts must be folders: the artifact. A file directly in the root or in
        // a category folder is not part of any artifact and is never served.
        let Ok(Opened::Dir(artifact)) = paths::open_beneath(&root, &names[..2], Want::Dir) else {
            return not_found(key);
        };
        let opened = match &names[2..] {
            [] => Ok(Opened::Dir(artifact)),
            rest => paths::open_beneath(&artifact, rest, Want::Any),
        };
        match opened {
            Ok(Opened::File(file)) if !slash => self.file(req, origin, key, file, names[names.len() - 1]),
            Ok(Opened::Dir(dir)) if slash => match dir.open_file("index.html") {
                Ok(file) => self.file(req, origin, key, file, "index.html"),
                Err(_) => not_found(key),
            },
            Ok(Opened::Dir(_)) => {
                // A folder without the slash. The address is built again from the checked
                // names, so nothing the request sent reaches the header undecoded.
                let to: String = names.iter().map(|n| format!("{}/", crate::util::url_part(n))).collect();
                Response::new(301, self.page_headers(origin, key)).with("Location", &format!("/a/{to}"))
            }
            _ => not_found(key),
        }
    }

    fn file(&self, req: &Request, origin: &str, key: Option<&Key>, mut file: File, name: &str) -> Response {
        let cfg = self.store.config();
        let headers = self.page_headers(origin, key);
        let Ok(stat) = paths::fstat(&file) else {
            return Response::text(404, headers, "not found\n");
        };
        let ctype = http::content_type(name);
        let base = |status: u16| Response::new(status, headers.clone()).with("Content-Type", ctype);
        if ctype.starts_with("text/html") {
            // A page over the limit is served as it is, with nothing added, and streamed.
            if stat.size > cfg.limits.html_bytes {
                let body = Body::File { file, start: 0, len: stat.size };
                return Response { body, ..base(200).with("Accept-Ranges", "bytes") };
            }
            let mut data = Vec::with_capacity(stat.size as usize);
            if (&mut file).take(cfg.limits.html_bytes).read_to_end(&mut data).is_err() {
                return Response::text(404, headers, "not found\n");
            }
            if cfg.pages.skeleton {
                data = page::with_skeleton(data);
            }
            match req.query_value("check").as_deref() {
                Some("measure") => data = page::splice_early(data, page::MEASURE_JS.as_bytes()),
                // Any other `check` value adds nothing: a headless run must not hold a
                // reload request open.
                Some(v) if !v.is_empty() => {}
                _ => {
                    if let (true, Some(key)) = (self.opts.reload, key) {
                        let script = page::reload_script(key, &self.watch.token(&self.store, key));
                        data = page::splice_before_body_end(data, script.as_bytes());
                    }
                }
            }
            return base(200).with("Accept-Ranges", "bytes").bytes(data);
        }
        let (status, start, len) = match http::range(req.single("range"), stat.size) {
            Range::Whole => (200, 0, stat.size),
            Range::Part(a, b) => (206, a, b - a + 1),
            Range::Unmet => {
                return Response::text(416, headers, "").with("Content-Range", &format!("bytes */{}", stat.size));
            }
        };
        let mut resp = base(status).with("Accept-Ranges", "bytes");
        if status == 206 {
            resp = resp.with("Content-Range", &format!("bytes {start}-{}/{}", start + len - 1, stat.size));
        }
        Response { body: Body::File { file, start, len }, ..resp }
    }

    /// `/_/wait/<category>/<slug>?sig=<token>`. A token that is not the
    /// current one of that artifact, and any token for a folder that is not there, gets the
    /// picture at once. The current one is held until the folder changes, then gets the picture;
    /// after the hold time, 204.
    fn wait(&self, req: &Request, origin: &str, rest: &str) -> Response {
        let headers = || policy::own(Some(origin), Own::Wait);
        let Some(key) = Key::parse(rest) else {
            return Response::text(404, policy::own(Some(origin), Own::Plain), "not found\n");
        };
        let pixel = || Response::new(200, headers()).with("Content-Type", "image/gif").bytes(PIXEL.to_vec());
        let token = req.query_value("sig").unwrap_or_default();
        if !self.watch.knows_tag(&key, &token) {
            return pixel();
        }
        let Some(held) = self.watch.signature(&self.store, &key, Duration::ZERO) else {
            return pixel();
        };
        if token != self.watch.token_for(&key, held) {
            return pixel();
        }
        let deadline = Instant::now() + self.opts.hold;
        let nap = self.opts.poll.min(Duration::from_millis(50));
        loop {
            let next = Instant::now() + self.opts.poll;
            while Instant::now() < next {
                if self.stop.load(Ordering::Relaxed) || Instant::now() >= deadline {
                    return Response::new(204, headers());
                }
                std::thread::sleep(nap);
            }
            // Waiting pages of one folder share a scan: a signature just taken is reused.
            if self.watch.signature(&self.store, &key, self.opts.poll.mul_f32(0.9)) != Some(held) {
                // Let a write of several files land before the page reloads (v1's 0.3 s).
                std::thread::sleep(self.opts.settle);
                return pixel();
            }
        }
    }

    /// `/`: the plain list, or what stands in for it.
    fn index(&self, req: &Request, origin: &str) -> Response {
        let own = policy::own(Some(origin), Own::Plain);
        if !self.opts.index {
            return match &self.opts.app_url {
                Some(app) => Response::new(308, own).with("Location", &format!("{app}/")),
                None => Response::text(404, own, "not found\n"),
            };
        }
        let query = req.query_value("q").unwrap_or_default();
        match self.store.list() {
            Ok(listing) => Response::new(200, own)
                .with("Content-Type", "text/html; charset=utf-8")
                .bytes(super::index::render(&listing, &query).into_bytes()),
            Err(_) => Response::text(404, own, "the store cannot be read\n"),
        }
    }
}

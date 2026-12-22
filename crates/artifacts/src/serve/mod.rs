//! The content port: a small blocking transport around `Handler::respond`.
//! `std::net`, one thread per connection, a cap. It reads a request line and headers and never
//! a body.
//!
//! The listener is on loopback and nothing can change that: the address below is a constant,
//! and no flag, variable or config key reaches it.

// Public for the tests that call `Handler::respond` directly; not an interface (see lib.rs).
#[doc(hidden)]
pub mod handler;
#[doc(hidden)]
pub mod http;
#[doc(hidden)]
pub mod index;
#[doc(hidden)]
pub mod page;
#[doc(hidden)]
pub mod policy;
#[doc(hidden)]
pub mod watch;

use crate::config::{is_origin, Config};
use crate::error::{Code, Error, Result};
use crate::store::Store;
use handler::Handler;
use std::io::Read;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// How one server behaves. `Options::from_config` gives what the config says; herdd changes
/// `index`, `frame_ancestors`, `app_url` and `history`.
#[derive(Debug, Clone)]
pub struct Options {
    /// A plain list of the store at `/`.
    pub index: bool,
    /// Open pages reload when their folder changes.
    pub reload: bool,
    /// Other origins that may show a page in a frame.
    pub frame_ancestors: Vec<String>,
    /// The app's origin: old app paths on this port redirect there.
    pub app_url: Option<String>,
    /// Run the catch-all commit loop.
    pub history: bool,
    /// `None`: `serve.port` of the config. Tests pass `Some(0)`.
    pub port: Option<u16>,
    pub max_connections: usize,
    /// How long a reload request is held before it is answered 204.
    pub hold: Duration,
    /// How often a held request looks at its folder.
    pub poll: Duration,
    /// The pause after a change is seen, so a write of several files can land.
    pub settle: Duration,
    /// How long a request line and headers may take to arrive.
    pub request_time: Duration,
}

impl Options {
    pub fn from_config(cfg: &Config) -> Options {
        Options {
            index: cfg.index,
            reload: cfg.reload,
            frame_ancestors: cfg.frame_ancestors.clone(),
            app_url: None,
            history: true,
            port: None,
            max_connections: cfg.max_connections,
            hold: Duration::from_secs(25),
            poll: Duration::from_secs(1),
            settle: Duration::from_millis(300),
            request_time: Duration::from_secs(5),
        }
    }
}

pub struct Server {
    listener: TcpListener,
    handler: Arc<Handler>,
    store: Store,
    opts: Options,
}

/// A server running on its own threads.
pub struct Running {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handler: Arc<Handler>,
    threads: Vec<JoinHandle<()>>,
}

impl Server {
    /// Bind the loopback address and the configured port. The only bind in the crate.
    pub fn bind(store: &Store, opts: Options) -> Result<Server> {
        let port = opts.port.unwrap_or(store.config().port);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                Error::new(Code::PortInUse, format!("port {port} on 127.0.0.1 is taken"))
            } else {
                Error::io(format!("cannot listen on 127.0.0.1:{port}"), &e)
            }
        })?;
        Server::from_listener(store, opts, listener)
    }

    /// Serve on a socket the caller brings. A listener that is not on loopback is refused.
    pub fn from_listener(store: &Store, opts: Options, listener: TcpListener) -> Result<Server> {
        let addr = listener.local_addr().map_err(|e| Error::io("cannot read the listener's address", &e))?;
        admit(addr, &opts)?;
        let handler = Arc::new(Handler::new(store, opts.clone(), addr.port())?);
        Ok(Server { listener, handler, store: store.clone(), opts })
    }

    pub fn addr(&self) -> SocketAddr {
        self.listener.local_addr().expect("a bound listener has an address")
    }

    /// `http://<url_host>:<port>` with the port the listener really has.
    pub fn url(&self) -> String {
        format!("http://{}:{}", self.store.config().url_host, self.addr().port())
    }

    pub fn handler(&self) -> &Handler {
        &self.handler
    }

    /// Serve on the calling thread until the process ends.
    pub fn run(self) {
        let stop = Arc::new(AtomicBool::new(false));
        let history = self.history_thread(&stop);
        accept_loop(&self.listener, &self.handler, &self.opts, &stop);
        if let Some(t) = history {
            let _ = t.join();
        }
    }

    /// Serve on threads of its own; `Running::stop` ends them.
    pub fn spawn(self) -> Running {
        let stop = Arc::new(AtomicBool::new(false));
        let addr = self.addr();
        let mut threads: Vec<JoinHandle<()>> = self.history_thread(&stop).into_iter().collect();
        let handler = self.handler.clone();
        let flag = stop.clone();
        threads.push(std::thread::spawn(move || accept_loop(&self.listener, &self.handler, &self.opts, &flag)));
        Running { addr, stop, handler, threads }
    }

    fn history_thread(&self, stop: &Arc<AtomicBool>) -> Option<JoinHandle<()>> {
        if !self.opts.history {
            return None;
        }
        let (store, stop) = (self.store.clone(), stop.clone());
        Some(std::thread::spawn(move || crate::history::run_loop(&store, &stop)))
    }
}

impl Running {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn handler(&self) -> &Handler {
        &self.handler
    }

    /// Stop accepting, end held requests and wait for the server's own threads.
    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        self.handler.stop_flag().store(true, Ordering::Relaxed);
        for t in self.threads {
            let _ = t.join();
        }
    }
}

/// The content origin inside another program's listener: herdd answers the board on one host
/// name and hands every request for the content host name to this, on the same port. The
/// routing and every header are `Handler::respond`'s, exactly as on `Server`; the caller owns
/// the socket and has already read the request. The catch-all commit loop is not run here.
pub struct Embedded {
    handler: Arc<Handler>,
    open: Arc<AtomicUsize>,
    max_connections: usize,
}

impl Embedded {
    /// `port` is the port the caller's listener really has: the `Host` check compares against
    /// it. The same checks as `Server::from_listener` apply to the origins in `opts`.
    pub fn new(store: &Store, opts: Options, port: u16) -> Result<Embedded> {
        admit(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), &opts)?;
        let max_connections = opts.max_connections;
        let handler = Arc::new(Handler::new(store, opts, port)?);
        Ok(Embedded { handler, open: Arc::new(AtomicUsize::new(0)), max_connections })
    }

    pub fn handler(&self) -> &Handler {
        &self.handler
    }

    /// The answer to one request, with the connection cap applied: over it, 503.
    pub fn respond(&self, req: &http::Request) -> http::Response {
        if self.open.fetch_add(1, Ordering::SeqCst) >= self.max_connections {
            self.open.fetch_sub(1, Ordering::SeqCst);
            return http::Response::text(503, policy::own(None, policy::Own::Plain), "too many connections\n")
                .with("Retry-After", "2");
        }
        let _slot = Slot(self.open.clone());
        self.handler.respond(req)
    }

    /// Answer one request on `stream` and close it. Blocks: a reload request is held up to
    /// `Options::hold`.
    pub fn serve(&self, stream: &mut TcpStream, req: &http::Request) {
        let head_only = req.method == "HEAD";
        let mut resp = self.respond(req);
        let _ = http::write_response(stream, &mut resp, head_only);
        let _ = stream.shutdown(Shutdown::Write);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
        let _ = stream.read(&mut [0u8; 1024]);
    }

    /// End every held reload request now.
    pub fn stop(&self) {
        self.handler.stop_flag().store(true, Ordering::Relaxed);
    }
}

/// What `Server::from_listener` checks before it serves anything: the listener is on a
/// loopback address, and every origin that goes into a response header (`frame_ancestors`,
/// `app_url`) is a plain origin.
pub fn admit(addr: SocketAddr, opts: &Options) -> Result<()> {
    if !addr.ip().is_loopback() {
        return Err(Error::new(Code::Unverified, format!("refusing to serve on {addr}: not a loopback address")));
    }
    for origin in opts.frame_ancestors.iter().chain(opts.app_url.iter()) {
        if !is_origin(origin) {
            return Err(Error::config(format!("{origin:?} is not a plain origin (https://host or http://host:port)")));
        }
    }
    Ok(())
}

/// Lowers the count of open connections when a connection thread ends, however it ends.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn accept_loop(listener: &TcpListener, handler: &Arc<Handler>, opts: &Options, stop: &AtomicBool) {
    let open = Arc::new(AtomicUsize::new(0));
    // Non-blocking accept with a short poll, so `stop` is seen without anyone connecting.
    let _ = listener.set_nonblocking(true);
    while !stop.load(Ordering::Relaxed) {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let mut fd = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: one valid pollfd; the call only waits.
                unsafe { libc::poll(&mut fd, 1, 100) };
                continue;
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        if open.fetch_add(1, Ordering::SeqCst) >= opts.max_connections {
            open.fetch_sub(1, Ordering::SeqCst);
            busy(stream);
            continue;
        }
        let slot = Slot(open.clone());
        let (handler, opts) = (handler.clone(), opts.clone());
        let started = std::thread::Builder::new().name("artifacts-conn".into()).spawn(move || {
            let _slot = slot;
            connection(stream, &handler, &opts);
        });
        // When no thread could be started the closure, the slot and the stream are dropped:
        // the peer sees a close.
        drop(started);
    }
}

/// Over the cap: 503 and close, without a thread.
fn busy(mut stream: TcpStream) {
    // Take what the peer already sent, so closing does not reset the connection under the answer.
    let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
    let _ = stream.read(&mut [0u8; 4096]);
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let mut resp = http::Response::text(503, policy::own(None, policy::Own::Plain), "too many connections\n")
        .with("Retry-After", "2");
    let _ = http::write_response(&mut stream, &mut resp, false);
    let _ = stream.shutdown(Shutdown::Both);
}

/// One request, one response, close.
fn connection(mut stream: TcpStream, handler: &Handler, opts: &Options) {
    let limit = handler.header_limit();
    let refuse = |status: u16, text: &str| http::Response::text(status, policy::own(None, policy::Own::Plain), text);
    let (mut resp, head_only) = match http::read_request(&mut stream, limit, opts.request_time) {
        Ok(req) => {
            let head_only = req.method == "HEAD";
            (handler.respond(&req), head_only)
        }
        Err(http::ReadError::Closed) => return,
        Err(http::ReadError::TooLarge) => (refuse(431, "request headers too large\n"), false),
        Err(http::ReadError::Bad) => (refuse(400, "bad request\n"), false),
    };
    let _ = http::write_response(&mut stream, &mut resp, head_only);
    let _ = stream.shutdown(Shutdown::Write);
    // Read what is left for a moment, so the peer gets the answer before the close.
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.read(&mut [0u8; 1024]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(change: impl FnOnce(&mut Options)) -> Options {
        let mut o = Options {
            index: true,
            reload: true,
            frame_ancestors: Vec::new(),
            app_url: None,
            history: false,
            port: Some(0),
            max_connections: 4,
            hold: Duration::from_secs(1),
            poll: Duration::from_millis(50),
            settle: Duration::from_millis(10),
            request_time: Duration::from_secs(1),
        };
        change(&mut o);
        o
    }

    #[test]
    fn s2_admit_takes_only_loopback_addresses() {
        let plain = opts(|_| {});
        for ok in ["127.0.0.1:4000", "127.8.9.1:1", "[::1]:4000"] {
            assert!(admit(ok.parse().unwrap(), &plain).is_ok(), "{ok}");
        }
        for bad in ["0.0.0.0:4000", "192.168.1.5:4000", "10.0.0.1:80", "[::]:4000", "[fe80::1]:4000", "169.254.1.1:1"] {
            let err = admit(bad.parse().unwrap(), &plain).unwrap_err();
            assert_eq!(err.code.exit(), 9, "{bad}");
        }
    }

    #[test]
    fn admit_takes_only_plain_origins_for_the_headers() {
        let addr: SocketAddr = "127.0.0.1:4000".parse().unwrap();
        let good = opts(|o| {
            o.frame_ancestors = vec!["http://127.0.0.1:4849".into(), "https://app.example".into()];
            o.app_url = Some("http://127.0.0.1:4849".into());
        });
        assert!(admit(addr, &good).is_ok());
        let bad_values = [
            "*",
            "'self'",
            "http://127.0.0.1:4849/",
            "http://127.0.0.1:4849/path",
            "http://a.example; script-src *",
            "http://a.example\r\nSet-Cookie: x=1",
            "javascript:alert(1)",
            "",
        ];
        for bad in bad_values {
            let in_frames = opts(|o| o.frame_ancestors = vec!["https://ok.example".into(), bad.into()]);
            assert_eq!(admit(addr, &in_frames).unwrap_err().code.exit(), 8, "frame_ancestors {bad:?}");
            let as_app = opts(|o| o.app_url = Some(bad.into()));
            assert_eq!(admit(addr, &as_app).unwrap_err().code.exit(), 8, "app_url {bad:?}");
        }
    }
}

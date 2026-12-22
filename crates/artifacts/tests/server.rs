//! The real listener on port 0: the transport's limits, loopback, and `artifacts serve`.

mod common;
use artifacts::serve::{Options, Server};
use common::{http_get, raw, status, World};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Stdio;
use std::time::{Duration, Instant};

fn serve(w: &World, change: impl FnOnce(&mut Options)) -> artifacts::serve::Running {
    let store = w.store();
    let mut opts = Options::from_config(store.config());
    opts.port = Some(0);
    opts.history = false;
    opts.request_time = Duration::from_millis(400);
    change(&mut opts);
    Server::bind(&store, opts).unwrap().spawn()
}

fn world() -> World {
    let w = World::new();
    w.artifact("reviews", "widget", "<!doctype html><body><h1>Widget</h1></body>");
    std::fs::write(w.root.join("reviews/widget/data.bin"), b"0123456789").unwrap();
    w
}

#[test]
fn safety_7_4_s2_the_listener_is_on_loopback() {
    let w = world();
    let running = serve(&w, |_| {});
    assert_eq!(running.addr().ip().to_string(), "127.0.0.1");
    assert_ne!(running.port(), 0);
    running.stop();
    // A caller's own socket is accepted when it is on loopback. The refusal of any other
    // address is tested on `serve::admit`, so no test ever opens a port to the network; that
    // `from_listener` calls `admit` is held here (a bad origin is refused on a loopback socket)
    // and by a source assertion in tests/safety.rs.
    let store = w.store();
    let mut bad = Options::from_config(store.config());
    bad.history = false;
    bad.frame_ancestors = vec!["*".into()];
    let refused = Server::from_listener(&store, bad, TcpListener::bind("127.0.0.1:0").unwrap());
    assert_eq!(refused.err().map(|e| e.code.exit()), Some(8), "from_listener runs admit()");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut opts = Options::from_config(store.config());
    opts.history = false;
    let running = Server::from_listener(&store, opts, listener).unwrap().spawn();
    assert_eq!(status(&http_get(port, "/_/id")), 200);
    running.stop();
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "stop closes the listener");
}

#[test]
fn h1_h2_h3_a_request_over_the_socket() {
    let w = world();
    let running = serve(&w, |_| {});
    let port = running.port();
    let answer = http_get(port, "/a/reviews/widget/?check=shot");
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    assert_eq!(body, "<!doctype html><body><h1>Widget</h1></body>");
    for needle in [
        "Content-Type: text/html; charset=utf-8",
        "Cache-Control: no-store",
        "Connection: close",
        &format!("Content-Length: {}", body.len()),
        "X-Content-Type-Options: nosniff",
        "Content-Security-Policy: sandbox ",
    ] {
        assert!(head.contains(needle), "{needle} not in {head}");
    }
    assert!(!head.to_lowercase().contains("set-cookie") && !head.to_lowercase().contains("access-control"));
    // HEAD is GET without the body.
    let h = raw(port, format!("HEAD /a/reviews/widget/data.bin HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes());
    let (head, body) = h.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK") && head.contains("Content-Length: 10") && body.is_empty(), "{h}");
    let ranged = raw(
        port,
        format!("GET /a/reviews/widget/data.bin HTTP/1.1\r\nHost: localhost:{port}\r\nRange: bytes=3-6\r\n\r\n")
            .as_bytes(),
    );
    assert!(ranged.starts_with("HTTP/1.1 206 ") && ranged.ends_with("\r\n\r\n3456"), "{ranged}");
    // The Host must be this listener's, port included.
    assert_eq!(status(&raw(port, b"GET /a/reviews/widget/ HTTP/1.1\r\nHost: evil.example\r\n\r\n")), 403);
    assert_eq!(status(&raw(port, format!("GET / HTTP/1.1\r\nHost: localhost:{}\r\n\r\n", port + 1).as_bytes())), 403);
    assert_eq!(status(&raw(port, b"GET / HTTP/1.1\r\n\r\n")), 403);
    assert_eq!(status(&http_get(port, "/api/send")), 404);
    assert_eq!(
        status(&raw(
            port,
            format!("POST /api/send HTTP/1.1\r\nHost: localhost:{port}\r\nX-Herd: 1\r\n\r\n").as_bytes()
        )),
        405
    );
    running.stop();
}

#[test]
fn safety_7_6_s3_limits_of_the_transport() {
    let w = world();
    let running = serve(&w, |_| {});
    let port = running.port();
    // A request with a body is answered 400 and the connection is closed.
    let with_body = raw(
        port,
        format!("GET /a/reviews/widget/ HTTP/1.1\r\nHost: localhost:{port}\r\nContent-Length: 5\r\n\r\nhello")
            .as_bytes(),
    );
    assert_eq!(status(&with_body), 400);
    assert!(!with_body.contains("Widget"));
    let chunked = raw(
        port,
        format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n").as_bytes(),
    );
    assert_eq!(status(&chunked), 400);
    // 17 KiB of headers: 431. Just under the limit: served.
    let pad = |n: usize| format!("GET /_/id HTTP/1.1\r\nHost: localhost:{port}\r\nX-Pad: {}\r\n\r\n", "a".repeat(n));
    assert_eq!(status(&raw(port, pad(17 * 1024).as_bytes())), 431);
    assert_eq!(status(&raw(port, pad(15 * 1024).as_bytes())), 200);
    // Headers that never end are cut off at the limit, not read for ever.
    let endless = format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\n{}", "X-A: b\r\n".repeat(4000));
    assert_eq!(status(&raw(port, endless.as_bytes())), 431);
    // A slow request: the head must arrive within the time limit, or the connection is closed.
    let mut slow = TcpStream::connect(("127.0.0.1", port)).unwrap();
    slow.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    slow.write_all(b"GET /a/reviews/widget/ HTTP/1.1\r\nHost: loc").unwrap();
    let start = Instant::now();
    let mut buf = Vec::new();
    let _ = slow.read_to_end(&mut buf);
    assert!(buf.is_empty(), "no answer to half a request");
    assert!(start.elapsed() < Duration::from_secs(3), "closed after the time limit, not held: {:?}", start.elapsed());
    // Dribbling one byte at a time does not extend the limit.
    let mut drip = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let start = Instant::now();
    let mut closed = false;
    for b in b"GET / HTTP/1.1\r\nHost: localhost\r\nX: yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy".iter().cycle().take(70)
    {
        if drip.write_all(&[*b]).is_err() {
            closed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = drip.set_read_timeout(Some(Duration::from_millis(500)));
    let got = drip.read(&mut [0u8; 16]);
    assert!(
        closed || matches!(got, Ok(0) | Err(_)),
        "the server gave up on the dribbling peer after {:?}",
        start.elapsed()
    );
    assert_eq!(status(&http_get(port, "/_/id")), 200, "and it still serves");
    running.stop();
}

#[test]
fn safety_7_6_the_65th_connection_gets_503() {
    let w = world();
    let running = serve(&w, |o| o.request_time = Duration::from_secs(3));
    let port = running.port();
    let idle: Vec<TcpStream> = (0..64).map(|_| TcpStream::connect(("127.0.0.1", port)).unwrap()).collect();
    std::thread::sleep(Duration::from_millis(300));
    let over = http_get(port, "/_/id");
    assert_eq!(status(&over), 503, "{over}");
    assert!(over.contains("Retry-After: 2"));
    drop(idle);
    let until = Instant::now() + Duration::from_secs(5);
    let mut again = 0;
    while Instant::now() < until && again != 200 {
        std::thread::sleep(Duration::from_millis(100));
        again = status(&http_get(port, "/_/id"));
    }
    assert_eq!(again, 200, "the slots come back when the idle connections go");
    running.stop();
}

#[test]
fn random_bytes_never_panic_and_always_get_an_answer_or_a_close() {
    let w = world();
    let running = serve(&w, |o| o.request_time = Duration::from_millis(60));
    let port = running.port();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let starts: [&[u8]; 6] =
        [b"", b"GET ", b"GET / HTTP/1.1\r\n", b"GET /a/", b"\r\n\r\n", b"POST /a/reviews/widget/ HTTP/1.1\r\nHost: "];
    for round in 0..150 {
        let mut junk = starts[round % starts.len()].to_vec();
        let len = (next() % 600) as usize;
        junk.extend((0..len).map(|_| (next() & 0xff) as u8));
        if round % 3 == 0 {
            junk.extend_from_slice(b"\r\n\r\n");
        }
        let answer = raw(port, &junk);
        assert!(
            answer.is_empty() || answer.starts_with("HTTP/1.1 4"),
            "round {round}: {:?}",
            &answer[..answer.len().min(80)]
        );
        assert!(!answer.contains("Widget"));
    }
    assert_eq!(status(&http_get(port, "/a/reviews/widget/")), 200, "the server is still up");
    running.stop();
}

/// Start `artifacts serve` and read its start line.
fn spawn_serve(w: &World, args: &[&str]) -> (std::process::Child, String) {
    let mut child = w.cmd().arg("serve").args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    (child, line)
}

#[test]
fn s1_s5_s6_s7_artifacts_serve() {
    let w = World::new();
    assert!(!w.root.exists());
    let (mut child, line) = spawn_serve(&w, &["--port", "0"]);
    assert!(w.root.is_dir(), "serve creates the root");
    // One start line with the time, the root and the URL.
    let words: Vec<&str> = line.split_whitespace().collect();
    assert_eq!(words[1..4], ["artifacts:", "serving", w.root.to_str().unwrap()], "{line}");
    assert!(words[0].ends_with('Z') && words[0].len() == 20);
    let url = words[5];
    let port: u16 = url.strip_prefix("http://localhost:").unwrap().parse().unwrap();
    w.artifact("plans", "x", "<p>hello</p>");
    assert!(http_get(port, "/a/plans/x/").contains("<p>hello</p>"));
    let id = http_get(port, "/_/id");
    assert!(id.contains(&format!("artifacts {} ", env!("CARGO_PKG_VERSION"))));
    // A second server on the same port exits 4 and says who holds it.
    let second = w.run(&["serve", "--port", &port.to_string(), "--json"]);
    second.fails(4, "port_in_use");
    assert!(second.stderr.contains("already being served"), "{}", second.stderr);
    // doctor and check see the same thing through the config's port.
    let doc = w.run_env(&["doctor", "--json"], &[("ARTIFACTS_PORT", &port.to_string())]).ok().json();
    let port_check = doc["result"]["checks"].as_array().unwrap().iter().find(|c| c["id"] == "port").unwrap().clone();
    assert!(port_check["note"].as_str().unwrap().contains("this store is being served"), "{port_check}");
    child.kill().unwrap();
    child.wait().unwrap();
    // Requests were written nowhere.
    let mut rest = String::new();
    child.stdout.take().unwrap().read_to_string(&mut rest).unwrap();
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    assert_eq!((rest.as_str(), err.as_str()), ("", ""), "no access log");
    // Another program on the port: exit 4, and the message does not claim it is ours.
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = other.local_addr().unwrap().port();
    let r = w.run(&["serve", "--port", &taken.to_string(), "--json"]);
    r.fails(4, "port_in_use");
    assert!(r.stderr.contains("another program"), "{}", r.stderr);
    // --json prints one document when the listener is up.
    let (mut child, line) = spawn_serve(&w, &["--port", "0", "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(doc["command"], "serve");
    let keys: Vec<&str> = doc["result"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["url", "root", "port", "pid"]);
    assert_eq!(doc["result"]["pid"], child.id());
    child.kill().unwrap();
    child.wait().unwrap();
}

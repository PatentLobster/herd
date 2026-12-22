//! The helpers that need no daemon: temp homes, the profile builder, clean-env commands, and
//! the web owner against a tiny in-test HTTP responder.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use herd_protocol::Home;
use herd_testkit::*;
use serde_json::{json, Value};

// ---------------------------------------------------------------- temp_home

#[test]
fn temp_home_is_under_the_target_dir_passes_p1a_and_goes_away() {
    let t = temp_home();
    let root = t.path();
    assert!(root.is_dir());
    assert!(root.starts_with(
        workspace_target_dir()
            .canonicalize()
            .unwrap()
            .join("herd-test-homes")
    ));
    let roots = [
        std::env::temp_dir(),
        PathBuf::from("/tmp"),
        PathBuf::from("/private/tmp"),
    ];
    assert_eq!(t.home.check_placement(&roots), vec![]);
    assert!(t.home.socket().as_os_str().len() < 104);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let other = temp_home();
    assert_ne!(other.path(), root, "fresh each time");
    drop(t);
    assert!(!root.exists(), "removed on drop");
}

#[test]
fn example_profile_dir_is_in_the_workspace() {
    let d = example_profile_dir();
    assert!(d.join("profile.toml").is_file(), "{}", d.display());
    assert!(d.starts_with(workspace_root()));
}

// ----------------------------------------------------------- ProfileBuilder

#[test]
fn profile_builder_sets_keys_overrides_templates_and_writes() {
    let t = temp_home();
    let b = ProfileBuilder::example()
        .set(
            "profile.toml",
            "watch.herdr_socket",
            "/home/user/herdr.sock".into(),
        )
        .set("policy.toml", "levels.\"session.start\"", "auto".into())
        .set(
            "harness/claude.override.toml",
            "probe.tested",
            "=2.1.325".into(),
        )
        .unset("profile.toml", "digest.at")
        .template("prompts/worker.md", "reply with the single word ok\n");
    b.write(&t.home).unwrap();
    let dir = t.home.profile_dir();
    let profile: toml::Table =
        toml::from_str(&std::fs::read_to_string(dir.join("profile.toml")).unwrap()).unwrap();
    assert_eq!(
        profile["watch"]["herdr_socket"].as_str(),
        Some("/home/user/herdr.sock")
    );
    assert_eq!(
        profile["watch"]["herdr_poll_ms"].as_integer(),
        Some(1000),
        "the rest is kept"
    );
    assert!(profile["digest"].get("at").is_none());
    let policy: toml::Table =
        toml::from_str(&std::fs::read_to_string(dir.join("policy.toml")).unwrap()).unwrap();
    assert_eq!(policy["levels"]["session.start"].as_str(), Some("auto"));
    assert_eq!(policy["levels"]["pr.merge"].as_str(), Some("click"));
    let ov = std::fs::read_to_string(dir.join("harness/claude.override.toml")).unwrap();
    assert!(ov.contains("tested = \"=2.1.325\""), "{ov}");
    assert_eq!(
        std::fs::read_to_string(dir.join("templates/prompts/worker.md")).unwrap(),
        "reply with the single word ok\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("templates/nudges/pointer.txt")).unwrap(),
        "herd: there is news for you. Run: herd events\n",
        "other templates are copied unchanged"
    );
    assert!(dir.join("rules.toml").is_file());
}

#[test]
fn for_tests_points_every_path_at_the_scratch_dir_and_writes_an_artifacts_config() {
    let t = temp_home();
    let scratch = test_dir();
    let s = scratch.path();
    let sock = s.join("herdr.sock");
    let b = ProfileBuilder::example().for_tests(&sock, s);
    b.write(&t.home).unwrap();
    let profile: toml::Table = toml::from_str(
        &std::fs::read_to_string(t.home.profile_dir().join("profile.toml")).unwrap(),
    )
    .unwrap();
    let paths = profile["paths"].as_table().unwrap();
    for key in [
        "repos_root",
        "worktrees_root",
        "worker_cwd",
        "artifacts_config",
    ] {
        let p = PathBuf::from(paths[key].as_str().unwrap());
        assert!(p.starts_with(s), "{key} = {}", p.display());
    }
    assert!(Path::new(paths["repos_root"].as_str().unwrap()).is_dir());
    assert!(Path::new(paths["worktrees_root"].as_str().unwrap()).is_dir());
    for root in paths["write_roots"].as_array().unwrap() {
        assert!(Path::new(root.as_str().unwrap()).starts_with(s));
    }
    for plan in profile["plans"].as_array().unwrap() {
        assert!(Path::new(plan["path"].as_str().unwrap()).starts_with(s));
    }
    assert_eq!(profile["web"]["port"].as_integer(), Some(0));
    assert_eq!(profile["watch"]["herdr_poll_ms"].as_integer(), Some(250));
    assert_eq!(
        profile["watch"]["herdr_socket"].as_str(),
        Some(sock.to_str().unwrap())
    );
    let text = std::fs::read_to_string(t.home.profile_dir().join("profile.toml")).unwrap();
    assert!(
        !text.contains("/home/user/repos"),
        "no example path is left in [paths]"
    );

    // The config is one the artifacts crate accepts: port 0, store under the scratch dir.
    let config = PathBuf::from(paths["artifacts_config"].as_str().unwrap());
    let mut env = artifacts::Env::default();
    env.set("HOME", s.to_string_lossy());
    env.set("ARTIFACTS_CONFIG", config.to_string_lossy());
    let cfg = artifacts::Config::load(&artifacts::LoadOptions {
        env: Some(env),
        port: None,
    })
    .unwrap();
    assert_eq!(cfg.port, 0);
    assert!(cfg.root.starts_with(s), "{}", cfg.root.display());
    assert!(cfg.state.starts_with(s), "{}", cfg.state.display());
    assert_eq!(cfg.file.as_deref(), Some(config.as_path()));
}

// ------------------------------------------------------------- CleanCommand

#[test]
fn clean_command_gives_the_child_only_what_the_test_names() {
    let t = temp_home();
    let extra = test_dir();
    let out = CleanCommand::new(Path::new("/usr/bin/env"), &t.home)
        .pane("w1:p3")
        .herd_session("s_01JF2Q8Z6T0V9W4K3M7N5P1R2S")
        .path_prepend(extra.path())
        .run(&[]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let mut names: Vec<&str> = out
        .stdout
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, _)| k)
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["HERDR_PANE_ID", "HERD_HOME", "HERD_SESSION", "HOME", "PATH"]
    );
    let var = |k: &str| {
        out.stdout
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .unwrap()
            .to_string()
    };
    assert_eq!(var("HERD_HOME"), t.path().to_string_lossy());
    assert_eq!(var("HERDR_PANE_ID"), "w1:p3");
    assert_eq!(
        var("PATH"),
        format!("{}:/usr/bin:/bin", extra.path().display())
    );
    assert_ne!(
        var("HOME"),
        std::env::var("HOME").unwrap_or_default(),
        "a fresh HOME"
    );

    // Without the ctx calls the child sees no pane and no session, whatever this process has.
    let bare = CleanCommand::new(Path::new("/usr/bin/env"), &t.home).run(&[]);
    assert!(!bare.stdout.contains("HERDR_"), "{}", bare.stdout);
    assert!(!bare.stdout.contains("HERD_SESSION"), "{}", bare.stdout);
}

#[test]
#[should_panic(expected = "never given to a child")]
fn clean_command_refuses_the_live_herdr_socket_variable() {
    let t = temp_home();
    let _ = CleanCommand::new(Path::new("/usr/bin/env"), &t.home).env("HERDR_SOCKET_PATH", "/x");
}

#[test]
fn clean_command_feeds_stdin_reports_codes_and_times() {
    let t = temp_home();
    let out = CleanCommand::new(Path::new("/bin/cat"), &t.home)
        .stdin(b"hello\nworld\n")
        .run(&[]);
    assert_eq!((out.code, out.stdout.as_str()), (0, "hello\nworld\n"));
    let out =
        CleanCommand::new(Path::new("/bin/sh"), &t.home).run(&["-c", "echo oops >&2; exit 3"]);
    assert_eq!(out.code, 3);
    assert_eq!(out.stderr, "oops\n");
    assert!(out.elapsed < Duration::from_secs(10));
    let out = CleanCommand::new(Path::new("/bin/sh"), &t.home).run(&["-c", "pwd"]);
    assert_eq!(
        out.stdout.trim_end(),
        t.path().to_string_lossy(),
        "runs in the home by default"
    );
    let out = CleanCommand::new(Path::new("/bin/sleep"), &t.home)
        .timeout(Duration::from_millis(200))
        .run(&["30"]);
    assert_eq!(out.code, 128 + 9, "killed");
    assert!(out.elapsed < Duration::from_secs(10));
}

// ------------------------------------------------------------- WebOwner

/// One recorded request: method, path, headers (lowercased names), body.
type Seen = (String, String, Vec<(String, String)>, String);

/// A tiny HTTP responder: `GET /auth` gives the page, `POST /api/session` with the code
/// `good` a cookie and the token; `/api/rpc` checks the owner headers and echoes; `/api/events`
/// streams two events, a keepalive and a gap.
fn responder() -> (std::net::SocketAddr, mpsc::Receiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let tx = tx.clone();
            thread::spawn(move || serve(stream, addr, tx));
        }
    });
    (addr, rx)
}

fn serve(stream: TcpStream, addr: std::net::SocketAddr, tx: mpsc::Sender<Seen>) {
    let mut r = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        r.read_line(&mut h).unwrap();
        let h = h.trim_end().to_string();
        if h.is_empty() {
            break;
        }
        let (k, v) = h.split_once(':').unwrap();
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
    }
    let get = |k: &str| headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let mut body = vec![
        0;
        get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    ];
    r.read_exact(&mut body).unwrap();
    let body = String::from_utf8(body).unwrap();
    let _ = tx.send((method.clone(), path.clone(), headers.clone(), body.clone()));
    let mut w = stream;
    let host_ok = get("host").as_deref() == Some(addr.to_string().as_str());
    match (method.as_str(), path.as_str()) {
        ("GET", "/auth") if host_ok => {
            write!(
                w,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 6\r\n\r\n<html>"
            )
            .unwrap();
        }
        ("POST", "/api/session")
            if host_ok
                && get("origin") == Some(format!("http://{addr}"))
                && get("content-type").as_deref() == Some("application/json")
                && serde_json::from_str::<Value>(&body)
                    .ok()
                    .map(|v| v["code"].clone())
                    == Some(json!("good")) =>
        {
            let body = r#"{"write_token":"tok-123","profile":"example"}"#;
            write!(
                w,
                "HTTP/1.1 200 OK\r\nSet-Cookie: herd_7f3a9c21=cookie-abc; HttpOnly; SameSite=Strict; Path=/\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        ("POST", "/api/rpc") => {
            let ok = host_ok
                && get("origin") == Some(format!("http://{addr}"))
                && get("content-type").as_deref() == Some("application/json")
                && get("x-herd-token").as_deref() == Some("tok-123")
                && get("cookie").as_deref() == Some("herd_7f3a9c21=cookie-abc");
            let (status, out) = if ok {
                let req: Value = serde_json::from_str(&body).unwrap();
                (
                    200,
                    json!({"id": req["id"], "result": {"echo": req["method"], "params": req["params"]}}),
                )
            } else {
                (
                    403,
                    json!({"id": "", "error": {"code": "unauthorized", "message": "no"}}),
                )
            };
            let out = out.to_string();
            write!(w, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{out}", out.len())
                .unwrap();
        }
        ("GET", p) if p.starts_with("/api/events") => {
            if get("cookie").as_deref() != Some("herd_7f3a9c21=cookie-abc") {
                let out = r#"{"id":"","error":{"code":"unauthorized","message":"no cookie"}}"#;
                write!(w, "HTTP/1.1 401 X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{out}", out.len())
                    .unwrap();
                return;
            }
            let chunked = p.contains("chunked=1");
            let since = get("last-event-id").unwrap_or_else(|| "none".into());
            let frames = [
                herd_protocol::sse_event(
                    "b4e10c55:1",
                    "herdd.started",
                    &format!(r#"{{"since":"{since}"}}"#),
                ),
                herd_protocol::SSE_KEEPALIVE.to_string(),
                herd_protocol::sse_event(
                    "b4e10c55:2",
                    "item.milestone",
                    r#"{"kind":"item.milestone"}"#,
                ),
                herd_protocol::sse_gap(r#"{"code":"gap"}"#),
            ];
            if chunked {
                write!(w, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
                for f in frames {
                    // Split each frame in two chunks to cross chunk boundaries mid-line.
                    let (a, b) = f.split_at(f.len() / 2);
                    for part in [a, b] {
                        write!(w, "{:x}\r\n{part}\r\n", part.len()).unwrap();
                        w.flush().unwrap();
                    }
                }
                write!(w, "0\r\n\r\n").unwrap();
            } else {
                write!(w, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\n\r\n").unwrap();
                for f in frames {
                    w.write_all(f.as_bytes()).unwrap();
                    w.flush().unwrap();
                }
            }
        }
        _ => {
            write!(w, "HTTP/1.1 404 X\r\nContent-Length: 0\r\n\r\n").unwrap();
        }
    }
}

#[test]
fn web_owner_takes_the_cookie_and_token_and_sends_the_owner_headers() {
    let (addr, seen) = responder();
    let owner = WebOwner::from_code_url(&format!("http://{addr}/auth#code=good")).unwrap();
    assert_eq!(owner.cookie(), "herd_7f3a9c21=cookie-abc");
    assert_eq!(owner.write_token(), "tok-123");
    // The page, without the fragment: a browser never sends it.
    let (m, p, h, _) = seen.recv().unwrap();
    assert_eq!((m.as_str(), p.as_str()), ("GET", "/auth"));
    assert!(h.contains(&("host".into(), addr.to_string())));
    // The code goes only in the body of the POST, with the page's Origin and no cookie.
    let (m, p, h, body) = seen.recv().unwrap();
    assert_eq!((m.as_str(), p.as_str()), ("POST", "/api/session"));
    assert!(h.contains(&("origin".into(), format!("http://{addr}"))));
    assert!(h.contains(&("sec-fetch-site".into(), "same-origin".to_string())));
    assert!(!h.iter().any(|(k, _)| k == "cookie"), "{h:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["code"],
        "good"
    );

    let resp = owner.rpc("board.get", json!({"plan": "demo"}));
    assert_eq!(resp["result"]["echo"], "board.get", "{resp}");
    assert_eq!(resp["result"]["params"]["plan"], "demo");
    assert!(resp["id"].as_str().unwrap().starts_with('w'));
    let (m, p, h, body) = seen.recv().unwrap();
    assert_eq!((m.as_str(), p.as_str()), ("POST", "/api/rpc"));
    for (k, v) in [
        ("host", addr.to_string()),
        ("origin", format!("http://{addr}")),
        ("content-type", "application/json".to_string()),
        ("x-herd-token", "tok-123".to_string()),
        ("cookie", "herd_7f3a9c21=cookie-abc".to_string()),
    ] {
        assert!(h.contains(&(k.to_string(), v.clone())), "{k}: {h:?}");
    }
    let req: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(req["method"], "board.get");

    // A bad code is an error, not a panic.
    assert!(WebOwner::from_code_url(&format!("http://{addr}/auth#code=bad")).is_err());
    assert!(WebOwner::from_code_url(&format!("http://{addr}/auth?code=good")).is_err());
    assert!(WebOwner::from_code_url("https://127.0.0.1:1/auth#code=x").is_err());
}

#[test]
fn http_request_shows_refusals_with_their_status() {
    let (addr, _seen) = responder();
    let body = br#"{"id":"r1","method":"hello"}"#;
    let resp = http_request(
        addr,
        "POST",
        "/api/rpc",
        &[
            ("Host", &addr.to_string()),
            ("Content-Type", "application/json"),
        ],
        body,
    )
    .unwrap();
    assert_eq!(resp.status, 403);
    assert_eq!(resp.json().unwrap()["error"]["code"], "unauthorized");
    assert_eq!(resp.header("Content-Type"), Some("application/json"));
}

#[test]
fn sse_reader_yields_events_counts_keepalives_and_ends_after_the_gap() {
    let (addr, _seen) = responder();
    let owner = WebOwner::from_code_url(&format!("http://{addr}/auth#code=good")).unwrap();
    for query in ["since=0", "since=0&chunked=1"] {
        let mut sse = owner.sse_with(query, &[("Last-Event-ID", "b4e10c55:0")]);
        assert_eq!(sse.status, 200, "{query}");
        sse.set_timeout(Duration::from_secs(5));
        let first = sse.next_event().unwrap();
        assert_eq!(first.id.as_deref(), Some("b4e10c55:1"));
        assert_eq!(first.event.as_deref(), Some("herdd.started"));
        assert_eq!(
            first.json().unwrap()["since"],
            "b4e10c55:0",
            "Last-Event-ID was sent"
        );
        let second = sse.next_event().unwrap();
        assert_eq!(second.event.as_deref(), Some("item.milestone"));
        assert_eq!(sse.comments, 1, "{query}: the keepalive");
        let gap = sse.next_event().unwrap();
        assert_eq!(gap.event.as_deref(), Some("gap"));
        assert_eq!(gap.id, None);
        assert_eq!(gap.json().unwrap()["code"], "gap");
        assert!(sse.next_event().is_none(), "{query}: the stream ends");
    }
    // Without the cookie the answer is the error object, not a stream.
    let resp = http_request(
        addr,
        "GET",
        "/api/events?since=0",
        &[("Host", &addr.to_string())],
        b"",
    )
    .unwrap();
    assert_eq!(resp.status, 401);
}

#[test]
fn home_type_is_the_protocol_one() {
    // The testkit hands out herd_protocol::Home, the type every crate uses.
    let t = temp_home();
    let h: &Home = &t.home;
    assert!(h.db().starts_with(t.path()));
}

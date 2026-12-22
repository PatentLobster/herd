//! Story step 3: a client reads events by cursor.

mod common;

use std::time::{Duration, Instant};

use common::*;
use herd_protocol::{Ctx, Request, Response};
use herd_testkit::http_request;
use serde_json::{json, Value};

/// One request over the socket with an explicit ctx (none = a local shell).
async fn call(r: &Rig, method: &str, params: Value, ctx: Option<Ctx>) -> Value {
    let socket = r.home.home.socket();
    let method = method.to_string();
    tokio::task::spawn_blocking(move || {
        let mut req = Request::new("t", method, params.as_object().cloned().unwrap_or_default());
        req.ctx = ctx;
        match herd::client::call(&socket, &req, Duration::from_secs(15)).unwrap() {
            Response::Ok { result, .. } => json!({ "result": result }),
            Response::Err { error, .. } => json!({ "error": error }),
        }
    })
    .await
    .unwrap()
}

fn cursors(v: &Value) -> Vec<String> {
    v["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["cursor"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a3_events_by_cursor() {
    let mut r = Rig::ready().await;
    let (planner, ppane) = r.planner().await;
    let head = r.d().store().head();
    // since 0: from the oldest; next is the last cursor read.
    let all = call(
        &r,
        "events.read",
        json!({"since": "0", "limit": 1000}),
        None,
    )
    .await;
    let cs = cursors(&all);
    assert!(cs[0].ends_with(":1"), "{:?}", &cs[..3]);
    assert_eq!(all["result"]["next"], cs.last().unwrap().as_str());
    // since head: nothing, next = head.
    let h = call(&r, "events.read", json!({"since": "head"}), None).await;
    assert!(cursors(&h).is_empty());
    assert_eq!(h["result"]["next"], h["result"]["head"]);
    // A filter advances next over what does not match.
    let f = call(
        &r,
        "events.read",
        json!({"since": "0", "kinds": ["herdd.started"], "limit": 1000}),
        None,
    )
    .await;
    assert_eq!(cursors(&f).len(), 1);
    assert_eq!(
        f["result"]["next"], f["result"]["head"],
        "next advances over non-matching events"
    );
    // Gaps.
    let ahead = format!("{}:{}", head.epoch, head.seq + 1000);
    let g = call(&r, "events.read", json!({"since": ahead}), None).await;
    assert_eq!(g["error"]["code"], "gap");
    assert_eq!(g["error"]["detail"]["reason"], "ahead");
    let g = call(&r, "events.read", json!({"since": "deadbeef:1"}), None).await;
    assert_eq!(g["error"]["detail"]["reason"], "epoch_changed");
    // Named consumers: a local caller moves `local:` names only.
    let c1 = call(
        &r,
        "events.read",
        json!({"consumer": "local:a3", "ack": true}),
        None,
    )
    .await;
    assert!(c1.get("result").is_some(), "{c1}");
    assert_eq!(
        r.herd(
            None,
            None,
            &["item", "add", "demo", "x1", "--title", "one", "--kind", "task"]
        )
        .await
        .code,
        0
    );
    let c2 = call(
        &r,
        "events.read",
        json!({"consumer": "local:a3", "ack": true}),
        None,
    )
    .await;
    assert!(c2["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "item.created"));
    let c3 = call(
        &r,
        "events.read",
        json!({"consumer": "local:a3", "ack": true}),
        None,
    )
    .await;
    assert!(cursors(&c3).is_empty(), "the consumer moved");
    let refused = call(
        &r,
        "events.read",
        json!({"consumer": planner, "ack": true}),
        None,
    )
    .await;
    assert_eq!(
        refused["error"]["code"], "refused",
        "a local caller cannot move a session's consumer"
    );
    assert_eq!(refused["error"]["detail"]["reason"], "not_allowed");
    let refused = call(
        &r,
        "events.ack",
        json!({"consumer": planner, "cursor": head.to_string()}),
        None,
    )
    .await;
    assert_eq!(refused["error"]["detail"]["reason"], "not_allowed");
    let pctx = Ctx {
        session: Some(planner.clone()),
        pane: Some(ppane.clone()),
        ..Ctx::default()
    };
    let own = call(
        &r,
        "events.ack",
        json!({"consumer": planner, "cursor": head.to_string()}),
        Some(pctx.clone()),
    )
    .await;
    assert!(
        own.get("result").is_some(),
        "a session moves its own consumer: {own}"
    );
    let other = call(
        &r,
        "events.ack",
        json!({"consumer": "local:a3", "cursor": head.to_string()}),
        Some(pctx.clone()),
    )
    .await;
    assert_eq!(other["error"]["detail"]["reason"], "not_allowed");
    // wait_ms returns at the first matching event.
    let started = Instant::now();
    let waiter = {
        let socket = r.home.home.socket();
        tokio::task::spawn_blocking(move || {
            let req = Request::new(
                "w",
                "events.read",
                json!({"since": "head", "kinds": ["item.created"], "wait_ms": 8000})
                    .as_object()
                    .cloned()
                    .unwrap(),
            );
            herd::client::call(&socket, &req, Duration::from_secs(15)).unwrap()
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        r.herd(
            None,
            None,
            &["item", "add", "demo", "x2", "--title", "two", "--kind", "task"]
        )
        .await
        .code,
        0
    );
    let w = waiter.await.unwrap();
    let elapsed = started.elapsed();
    let Response::Ok { result, .. } = w else {
        panic!("{w:?}")
    };
    assert!(result["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "item.created"));
    assert!(
        elapsed < Duration::from_secs(3),
        "returned at the event, not at the timeout: {elapsed:?}"
    );
    // events.follow gets new events live.
    let socket = r.home.home.socket();
    let follow = tokio::task::spawn_blocking(move || {
        let req = Request::new(
            "f",
            "events.follow",
            json!({"since": "head", "kinds": ["item.created"]})
                .as_object()
                .cloned()
                .unwrap(),
        );
        let mut got = Vec::new();
        let first = herd::client::follow(&socket, &req, |line| {
            got.push(String::from_utf8_lossy(line).into_owned());
            false
        })
        .unwrap();
        (first, got)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        r.herd(
            None,
            None,
            &["item", "add", "demo", "x3", "--title", "three", "--kind", "task"]
        )
        .await
        .code,
        0
    );
    let (first, got) = tokio::time::timeout(Duration::from_secs(5), follow)
        .await
        .expect("follow line")
        .unwrap();
    let Response::Ok { result, .. } = first else {
        panic!("{first:?}")
    };
    assert_eq!(result["following"], true);
    let line: Value = serde_json::from_str(got[0].trim()).unwrap();
    assert_eq!(line["event"]["kind"], "item.created");
    assert_eq!(line["event"]["subject"]["item"], "demo/x3");
    let _ = r.owner().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a3_sse_frames_events_and_gap() {
    let mut r = Rig::ready().await;
    let owner = r.owner().await;
    let addr = r.d().web_addr();
    let host = addr.to_string();
    let origin = format!("http://{addr}");
    // Without the cookie: 401.
    let resp = tokio::task::spawn_blocking({
        let host = host.clone();
        move || http_request(addr, "GET", "/api/events?since=0", &[("Host", &host)], b"").unwrap()
    })
    .await
    .unwrap();
    assert_eq!(resp.status, 401);
    assert_eq!(resp.json().unwrap()["error"]["code"], "unauthorized");
    // Frames with the cookie.
    let o = owner.clone();
    let evs = tokio::task::spawn_blocking(move || {
        let mut sse = o.sse("since=0");
        let mut out = Vec::new();
        for _ in 0..3 {
            out.push(sse.next_event().expect("an event"));
        }
        out
    })
    .await
    .unwrap();
    for e in &evs {
        let data = e.json().unwrap();
        assert_eq!(e.id.as_deref(), data["cursor"].as_str(), "id is the cursor");
        assert_eq!(
            e.event.as_deref(),
            data["kind"].as_str(),
            "event is the kind"
        );
    }
    // Last-Event-ID is honoured as since.
    let k = evs[1].id.clone().unwrap();
    let o = owner.clone();
    let k2 = k.clone();
    let next = tokio::task::spawn_blocking(move || {
        o.sse_with("", &[("Last-Event-ID", &k2)])
            .next_event()
            .unwrap()
    })
    .await
    .unwrap();
    let seq = |c: &str| c.rsplit(':').next().unwrap().parse::<i64>().unwrap();
    assert_eq!(seq(next.id.as_deref().unwrap()), seq(&k) + 1);
    // A gap: event gap, then the stream ends.
    let o = owner.clone();
    let (gap, after) = tokio::task::spawn_blocking(move || {
        let mut sse = o.sse("since=deadbeef:1");
        (sse.next_event(), sse.next_event())
    })
    .await
    .unwrap();
    let gap = gap.expect("a gap frame");
    assert_eq!(gap.event.as_deref(), Some("gap"));
    assert_eq!(gap.json().unwrap()["code"], "gap");
    assert!(after.is_none(), "the stream ends after the gap");
    // POST checks: no token, wrong Origin, wrong Host.
    let body = br#"{"id":"x","method":"hello","params":{}}"#;
    let cookie = owner.cookie().to_string();
    let token = owner.write_token().to_string();
    let cases: Vec<(Vec<(String, String)>, u16)> = vec![
        (
            vec![
                ("Host".into(), host.clone()),
                ("Origin".into(), origin.clone()),
                ("Cookie".into(), cookie.clone()),
                ("Content-Type".into(), "application/json".into()),
            ],
            401,
        ),
        (
            vec![
                ("Host".into(), host.clone()),
                ("Origin".into(), "http://evil.example".into()),
                ("Cookie".into(), cookie.clone()),
                ("Content-Type".into(), "application/json".into()),
                ("X-Herd-Token".into(), token.clone()),
            ],
            403,
        ),
        (
            vec![
                ("Host".into(), "localhost:1".into()),
                ("Origin".into(), origin.clone()),
                ("Cookie".into(), cookie.clone()),
                ("Content-Type".into(), "application/json".into()),
                ("X-Herd-Token".into(), token.clone()),
            ],
            403,
        ),
    ];
    for (headers, want) in cases {
        let resp = tokio::task::spawn_blocking(move || {
            let h: Vec<(&str, &str)> = headers
                .iter()
                .map(|(a, b)| (a.as_str(), b.as_str()))
                .collect();
            http_request(addr, "POST", "/api/rpc", &h, body).unwrap()
        })
        .await
        .unwrap();
        assert_eq!(resp.status, want);
        assert_eq!(resp.json().unwrap()["error"]["code"], "unauthorized");
        assert!(
            resp.header("content-security-policy").is_some(),
            "W1 on errors too"
        );
    }
    // W1 headers.
    let resp = tokio::task::spawn_blocking(move || {
        http_request(addr, "GET", "/", &[("Host", &host)], b"").unwrap()
    })
    .await
    .unwrap();
    assert_eq!(resp.status, 200);
    let csp = resp.header("content-security-policy").unwrap();
    assert!(
        csp.contains("default-src 'self'")
            && csp.contains("frame-ancestors 'none'")
            && csp.contains("object-src 'none'")
    );
    assert_eq!(
        resp.header("cross-origin-resource-policy"),
        Some("same-origin")
    );
    assert_eq!(resp.header("x-content-type-options"), Some("nosniff"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a3_owner_only_rules_hold_on_the_socket() {
    let mut r = Rig::ready().await;
    let (planner, ppane) = r.planner().await;
    let planner_ctx = Some(Ctx {
        session: Some(planner.clone()),
        pane: Some(ppane.clone()),
        ..Ctx::default()
    });
    // An ack from the socket is owner_required and installs nothing (I4).
    let acked = r.home.home.acked_dir();
    let listing = |d: &std::path::Path| -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for e in walk(d) {
            out.push((
                e.display().to_string(),
                std::fs::read(&e).unwrap_or_default(),
            ));
        }
        out.sort();
        out
    };
    let before = listing(&acked);
    let profile_text = std::fs::read(r.home.home.profile_dir().join("profile.toml")).unwrap();
    let hash = herd_profile::ack::content_hash(&profile_text);
    for ctx in [None, planner_ctx.clone()] {
        let v = call(
            &r,
            "cmd.submit",
            json!({"id": "c_01JACKFROMSOCKET00000001", "kind": "ack",
                   "params": {"files": [{"file": "profile.toml", "content_hash": hash}]}}),
            ctx,
        )
        .await;
        assert_eq!(v["error"]["code"], "owner_required", "{v}");
    }
    assert_eq!(listing(&acked), before, "state/acked unchanged");
    // The owner's inbox cursor moves only for the owner on web.
    for ctx in [None, planner_ctx.clone()] {
        let v = call(
            &r,
            "events.ack",
            json!({"consumer": "inbox", "cursor": r.d().store().head().to_string()}),
            ctx.clone(),
        )
        .await;
        assert_eq!(v["error"]["code"], "refused", "{v}");
        assert_eq!(v["error"]["detail"]["reason"], "not_allowed", "{v}");
        let v = call(
            &r,
            "events.read",
            json!({"consumer": "inbox", "ack": true}),
            ctx,
        )
        .await;
        assert_eq!(v["error"]["detail"]["reason"], "not_allowed", "{v}");
    }
    assert!(r
        .d()
        .store()
        .read(|v| v.consumer("inbox"))
        .await
        .unwrap()
        .is_none());
    // limit above 1000 is a bad request, not a clamp.
    let v = call(
        &r,
        "events.read",
        json!({"since": "0", "limit": 1001}),
        None,
    )
    .await;
    assert_eq!(v["error"]["code"], "bad_request", "{v}");
    assert_eq!(v["error"]["detail"]["param"], "limit", "{v}");
    // A local caller has no inbox: an inbox read holds nothing.
    let v = call(
        &r,
        "events.read",
        json!({"since": "0", "inbox": true}),
        None,
    )
    .await;
    assert!(cursors(&v).is_empty(), "{v}");
    // The planner's inbox still works.
    let v = call(
        &r,
        "events.read",
        json!({"since": "0", "inbox": true, "limit": 1000}),
        planner_ctx,
    )
    .await;
    assert!(v.get("result").is_some(), "{v}");
}

fn walk(d: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(d) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a3_answers_that_carry_the_write_token_are_never_cached() {
    let mut r = Rig::ready().await;
    let owner = r.owner().await;
    // A second one-time code, exchanged by hand as a browser does.
    let out = r.herd(None, None, &["web", "open"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let rx = r.urls.take().unwrap();
    let url = tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(5)))
        .await
        .unwrap()
        .unwrap();
    let addr = owner.addr();
    let host = addr.to_string();
    // The code rides in the fragment: the browser GETs `/auth` without it.
    let code = url
        .strip_prefix(&format!("http://{host}/auth#code="))
        .unwrap_or_else(|| panic!("{url}"))
        .to_string();
    let (page, resp, again) = tokio::task::spawn_blocking({
        let (code, host) = (code.clone(), host.clone());
        move || {
            let origin = format!("http://{addr}");
            let body = format!(r#"{{"code":"{code}"}}"#);
            let h = [
                ("Host", host.as_str()),
                ("Origin", origin.as_str()),
                ("Sec-Fetch-Site", "same-origin"),
                ("Content-Type", "application/json"),
            ];
            (
                herd_testkit::http_request(addr, "GET", "/auth", &[("Host", &host)], b"").unwrap(),
                herd_testkit::http_request(addr, "POST", "/api/session", &h, body.as_bytes())
                    .unwrap(),
                herd_testkit::http_request(addr, "POST", "/api/session", &h, body.as_bytes())
                    .unwrap(),
            )
        }
    })
    .await
    .unwrap();
    // `/auth` is the board's page: it sets nothing and carries no token.
    assert_eq!(page.status, 200, "{page:?}");
    assert!(page.header("set-cookie").is_none(), "{page:?}");
    assert!(!String::from_utf8_lossy(&page.body).contains("write_token"));
    // `POST /api/session` spends the code: the cookie and the token, nothing cached, no
    // referrer.
    assert_eq!(resp.status, 200, "{resp:?}");
    assert_eq!(resp.header("cache-control"), Some("no-store"));
    assert_eq!(resp.header("referrer-policy"), Some("no-referrer"));
    let set = resp.header("set-cookie").unwrap().to_string();
    for flag in ["HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(set.contains(flag), "{flag}: {set}");
    }
    assert!(set.starts_with("herd_"), "{set}");
    let v = resp.json().unwrap();
    assert!(v["write_token"].is_string(), "{v}");
    assert_eq!(v["profile"], "example", "{v}");
    assert!(v["expires_at"].is_string(), "{v}");
    assert_ne!(
        v["write_token"],
        owner.write_token(),
        "a session of its own"
    );
    // The code is single use.
    assert_eq!(again.status, 401, "{again:?}");
    let cookie = set.split(';').next().unwrap().to_string();
    let token = v["write_token"].as_str().unwrap().to_string();
    // The cookie alone never gives the token back; with the token, `/api/rpc` answers, and
    // that answer is never cached either.
    let (session, rpc) = tokio::task::spawn_blocking({
        let (host, cookie) = (host.clone(), cookie.clone());
        move || {
            let session = herd_testkit::http_request(
                addr,
                "GET",
                "/api/session",
                &[("Host", &host), ("Cookie", &cookie)],
                b"",
            )
            .unwrap();
            let origin = format!("http://{addr}");
            let body = br#"{"id":"1","method":"hello","params":{}}"#;
            let rpc = herd_testkit::http_request(
                addr,
                "POST",
                "/api/rpc",
                &[
                    ("Host", &host),
                    ("Origin", &origin),
                    ("Cookie", &cookie),
                    ("Content-Type", "application/json"),
                    ("X-Herd-Token", &token),
                ],
                body,
            )
            .unwrap();
            (session, rpc)
        }
    })
    .await
    .unwrap();
    assert_ne!(session.status, 200, "{session:?}");
    assert!(
        !String::from_utf8_lossy(&session.body).contains("write_token"),
        "{session:?}"
    );
    assert_eq!(rpc.status, 200);
    assert_eq!(rpc.header("cache-control"), Some("no-store"));
    assert!(rpc.json().unwrap().get("result").is_some(), "{rpc:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a3_a_local_wait_waits_its_whole_time() {
    // A shell has no inbox, so its unfiltered wait finds nothing; it still waits the
    // time it asked for before exit 10, so a loop around it does not spin.
    let r = Rig::ready().await;
    let t = Instant::now();
    let out = r
        .herd(None, None, &["events", "--wait", "--wait-timeout", "1"])
        .await;
    assert_eq!(out.code, 10, "{out:?}");
    assert!(
        t.elapsed() >= Duration::from_millis(900),
        "{:?}",
        t.elapsed()
    );
}

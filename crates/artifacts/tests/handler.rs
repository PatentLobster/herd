//! `Handler::respond` over tables of requests: status, headers, body. No socket. These are the
//! tests that prove the safety rules for the content port.

mod common;
use artifacts::serve::http::{Request, Response};
use artifacts::serve::page;
use common::{body, csp, get, text, World, FAKE_PORT};
use std::os::unix::fs::symlink;
use std::time::{Duration, Instant};

const CANARY: &str = "CANARY-7f3a-must-never-be-served";

/// A store with two artifacts, a `.git` folder, loose files, and a canary beside the root.
fn world() -> World {
    let w = World::new();
    w.artifact(
        "reviews",
        "widget",
        "<!doctype html><html><head><title>W</title></head><body><h1>Widget</h1></body></html>",
    );
    w.artifact("plans", "other", "<p>other</p>");
    let dir = w.root.join("reviews/widget");
    std::fs::create_dir_all(dir.join("img")).unwrap();
    std::fs::write(dir.join("img/pic.png"), b"0123456789").unwrap();
    std::fs::write(dir.join("app.js"), "console.log(1)").unwrap();
    std::fs::write(dir.join("second.html"), "<p>second</p>").unwrap();
    std::fs::create_dir_all(dir.join(".hidden")).unwrap();
    std::fs::write(dir.join(".hidden/y"), CANARY).unwrap();
    std::fs::write(dir.join(".env"), CANARY).unwrap();
    std::fs::create_dir_all(w.root.join(".git")).unwrap();
    std::fs::write(w.root.join(".git/config"), CANARY).unwrap();
    std::fs::write(w.root.join("loose.txt"), CANARY).unwrap();
    std::fs::write(w.root.join("reviews/loose.txt"), CANARY).unwrap();
    std::fs::write(w.base.join("canary.txt"), CANARY).unwrap();
    w
}

fn assert_no_canary(resp: &mut Response, what: &str) {
    let b = text(resp);
    assert!(!b.contains("CANARY"), "{what} leaked the canary");
    for (k, v) in &resp.headers {
        assert!(!v.contains("CANARY"), "{what}: header {k} leaked the canary");
    }
}

/// The header rules that hold for every response of the port.
fn assert_port_rules(resp: &Response, what: &str) {
    for forbidden in ["Access-Control-Allow-Origin", "Set-Cookie", "Access-Control-Allow-Credentials"] {
        assert!(resp.header(forbidden).is_none(), "{what}: {forbidden} must never be sent");
    }
    assert_eq!(resp.header("X-Content-Type-Options"), Some("nosniff"), "{what}");
    assert_eq!(resp.header("Cache-Control"), Some("no-store"), "{what}: H3");
    assert!(resp.header("Content-Security-Policy").is_some(), "{what}: a policy on every response");
}

fn assert_page_class(resp: &Response, what: &str) {
    assert_port_rules(resp, what);
    let policy = csp(resp);
    assert!(policy.starts_with("sandbox allow-scripts "), "{what}: {policy}");
    assert!(!policy.contains("allow-same-origin"), "{what}: the sandbox must keep an opaque origin");
    assert!(!policy.contains("allow-top-navigation"), "{what}");
    assert!(policy.contains("default-src 'none'"), "{what}");
    assert_eq!(resp.header("Referrer-Policy"), Some("no-referrer"), "{what}");
    assert!(
        resp.header("Cross-Origin-Resource-Policy").is_none(),
        "{what}: it would block a sandboxed page's own files"
    );
}

#[test]
fn r1_r3_only_artifact_paths_are_served() {
    let w = world();
    let h = w.handler();
    let mut ok = h.respond(&get("/a/reviews/widget/"));
    assert_eq!(ok.status, 200);
    assert_eq!(ok.header("Content-Type"), Some("text/html; charset=utf-8"));
    assert!(text(&mut ok).contains("<h1>Widget</h1>"));
    // A folder without the slash is a 301 to the slash; a folder gives its index.html.
    let r = h.respond(&get("/a/reviews/widget"));
    assert_eq!((r.status, r.header("Location")), (301, Some("/a/reviews/widget/")));
    assert_page_class(&r, "301");
    let r = h.respond(&get("/a/reviews/widget/img?x=1"));
    assert_eq!((r.status, r.header("Location")), (301, Some("/a/reviews/widget/img/")));
    assert_eq!(h.respond(&get("/a/reviews/widget/img/")).status, 404, "a folder without index.html");
    assert_eq!(h.respond(&get("/a/reviews/widget/app.js/")).status, 404, "a file is not a folder");
    assert_eq!(h.respond(&get("/a/reviews/widget/app.js")).status, 200);
    assert_eq!(h.respond(&get("/a/reviews/widget/img/pic.png")).status, 200);
    // v1 defect 3: nothing outside an artifact folder, and no dot name.
    for path in [
        "/a/",
        "/a",
        "/a/reviews",
        "/a/reviews/",
        "/a/loose.txt",
        "/a/reviews/loose.txt",
        "/a/.git/config",
        "/a/.git/",
        "/a/reviews/widget/.env",
        "/a/reviews/widget/.hidden/y",
        "/a/reviews/widget/.hidden/",
        "/a/.trash/x/index.html",
        "/a/reviews/nope/",
        "/a/nope/widget/",
        "/a/reviews/widget/nope.html",
    ] {
        let mut r = h.respond(&get(path));
        assert_eq!(r.status, 404, "{path}");
        assert_no_canary(&mut r, path);
        if path != "/a" {
            assert_page_class(&r, path);
        }
    }
    // A folder without meta.json is still served.
    std::fs::create_dir_all(w.root.join("misc/bare")).unwrap();
    std::fs::write(w.root.join("misc/bare/index.html"), "<p>bare</p>").unwrap();
    assert_eq!(h.respond(&get("/a/misc/bare/")).status, 200);
}

#[test]
fn safety_7_1_path_traversal_corpus_never_reaches_the_canary() {
    let w = world();
    let h = w.handler();
    let long = format!("/a/reviews/widget/{}", "a/".repeat(2600));
    let corpus: Vec<String> = [
        "/a/../canary.txt",
        "/a/reviews/../../canary.txt",
        "/a/reviews/widget/../../../canary.txt",
        "/a/reviews/widget/..",
        "/a/reviews/widget/../",
        "/a/reviews/widget/./index.html",
        "/a/reviews/./widget/",
        "/a/%2e%2e/canary.txt",
        "/a/reviews/%2e%2e/%2e%2e/canary.txt",
        "/a/reviews/widget/%2E%2E/%2E%2E/%2E%2E/canary.txt",
        "/a/reviews/widget/..%2f..%2f..%2fcanary.txt",
        "/a/reviews/widget/%2e%2e%2f%2e%2e%2f%2e%2e%2fcanary.txt",
        "/a/reviews%2fwidget%2f..%2f..%2f..%2fcanary.txt",
        "/a/reviews/widget/..%5c..%5c..%5ccanary.txt",
        "/a/reviews/widget/%5c..%5ccanary.txt",
        "/a/reviews/widget/index.html%00.png",
        "/a/reviews/widget/%00",
        "/a/reviews/widget/%252e%252e/%252e%252e/canary.txt",
        "/a/reviews/widget/%25%32%65%25%32%65/canary.txt",
        "/a//canary.txt",
        "/a/reviews//widget/",
        "/a/reviews/widget//index.html",
        "//a/reviews/widget/",
        "/a//reviews/widget/",
        "/a/.git/config",
        "/a/reviews/widget/.hidden/y",
        "/a/x/.hidden/y",
        "/a/loose.txt",
        "/a/reviews/loose.txt",
        "/a/reviews/widget/%2egit",
        "/a/%2egit/config",
        "/a/reviews/widget/%2ehidden/y",
        "/a/reviews/widget/%2eenv",
        "/a/reviews/widget/%",
        "/a/reviews/widget/%zz",
        "/a/reviews/widget/%2",
        "/a/reviews/widget/%ff%fe",
        "/a/reviews/widget/index.html%0d%0aX-Injected:%201",
        "/a/reviews/widget/a%0ab/",
        "/a/~/canary.txt",
        "/a/reviews/widget/~",
        "/a/reviews/widget/C:%5ccanary.txt",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain([long, format!("/a/{}", "x".repeat(5000)), format!("/{}", "y".repeat(5000))])
    .collect();
    let abs = w.base.join("canary.txt");
    let encoded_abs = abs.to_str().unwrap().replace('/', "%2f");
    let extra = [
        format!("/a/reviews/widget/{encoded_abs}"),
        format!("/a{}", abs.display()),
        format!("/a/reviews/widget{}", abs.display()),
    ];
    for path in corpus.iter().chain(extra.iter()) {
        let mut r = h.respond(&get(path));
        assert_eq!(r.status, 404, "{path:.80}");
        assert_no_canary(&mut r, path);
        assert_port_rules(&r, path);
        for (k, v) in &r.headers {
            assert!(!v.contains('\n') && !v.contains('\r'), "{path:.60}: header {k} holds a line break");
        }
    }
}

#[test]
fn safety_7_2_symbolic_links_are_never_followed_by_the_server() {
    let w = world();
    let canary = w.base.join("canary.txt");
    let widget = w.root.join("reviews/widget");
    let outside = w.base.join("outside-dir");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("index.html"), CANARY).unwrap();
    std::fs::write(outside.join("meta.json"), "{\"title\": \"CANARY\"}").unwrap();
    symlink(&canary, widget.join("link.txt")).unwrap(); // a link to a file
    symlink(&outside, widget.join("linkdir")).unwrap(); // a link to a folder
    symlink(&outside, w.root.join("reviews/linked-artifact")).unwrap(); // the artifact folder is a link
    symlink(&outside, w.root.join("linked-category")).unwrap();
    symlink(w.root.join("plans/other"), w.root.join("reviews/alias")).unwrap(); // points to another artifact
    symlink(widget.join("app.js"), widget.join("inside-link.js")).unwrap(); // stays inside the root: still refused
    std::fs::create_dir_all(w.root.join("misc/metalink")).unwrap();
    symlink(outside.join("meta.json"), w.root.join("misc/metalink/meta.json")).unwrap();
    std::fs::write(w.root.join("misc/metalink/index.html"), "<p>fine</p>").unwrap();
    let h = w.handler();
    for path in [
        "/a/reviews/widget/link.txt",
        "/a/reviews/widget/linkdir/",
        "/a/reviews/widget/linkdir",
        "/a/reviews/widget/linkdir/index.html",
        "/a/reviews/linked-artifact/",
        "/a/reviews/linked-artifact",
        "/a/reviews/linked-artifact/index.html",
        "/a/linked-category/x/",
        "/a/reviews/alias/",
        "/a/reviews/alias/index.html",
        "/a/reviews/widget/inside-link.js",
        "/a/misc/metalink/meta.json",
    ] {
        let mut r = h.respond(&get(path));
        assert_eq!(r.status, 404, "{path}");
        assert_no_canary(&mut r, path);
    }
    assert_eq!(h.respond(&get("/a/misc/metalink/")).status, 200, "the page beside a linked meta.json is a plain file");
    // The listing and the commands refuse them too.
    let listing = w.store().list().unwrap();
    let paths: Vec<String> = listing.artifacts.iter().map(|a| a.key.path()).collect();
    assert_eq!(paths, ["plans/other", "reviews/widget"], "no linked folder is listed");
    assert_eq!(listing.skipped.len(), 1);
    assert!(listing.skipped[0].reason.contains("symbolic link"), "{:?}", listing.skipped);
    let mut index = h.respond(&get("/"));
    assert_no_canary(&mut index, "the index");
    for dir in ["reviews/linked-artifact", "reviews/alias", "linked-category/x"] {
        w.run(&["touch", dir, "--json"]).fails(5, "symlink");
        w.run(&["rm", dir, "--json"]).fails(5, "symlink");
        w.run(&["url", dir, "--json"]).fails(5, "symlink");
    }
    w.run(&["touch", outside.to_str().unwrap(), "--json"]).fails(5, "outside_root");
    w.run(&["touch", "misc/metalink", "--json"]).fails(5, "symlink");
    w.run(&["new", "linked-category", "x", "--title", "T", "--force", "--json"]).fails(5, "symlink");
    std::fs::write(w.base.join("src.html"), "<p>src</p>").unwrap();
    w.run(&["add", "reviews", "linked-artifact", "src.html", "--title", "T", "--json"]).fails(5, "symlink");
    assert_eq!(
        std::fs::read_to_string(outside.join("index.html")).unwrap(),
        CANARY,
        "nothing was written through a link"
    );
    assert_eq!(std::fs::read_to_string(outside.join("meta.json")).unwrap(), "{\"title\": \"CANARY\"}");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 2);
}

#[test]
fn safety_7_2_a_root_that_is_itself_a_link_works() {
    let w = world();
    let alias = w.base.join("store-alias");
    symlink(&w.root, &alias).unwrap();
    std::fs::write(
        &w.config_file,
        format!("[store]\nroot = {alias:?}\nstate = {:?}\n[serve]\nport = {}\n", w.state, w.port),
    )
    .unwrap();
    let h = w.handler();
    assert_eq!(h.respond(&get("/a/reviews/widget/")).status, 200);
    assert_eq!(w.store().list().unwrap().artifacts.len(), 2);
    let out = w.run(&["touch", "reviews/widget", "--json"]).ok().json();
    assert_eq!(out["result"]["dir"], serde_json::json!(w.root.join("reviews/widget")), "the resolved root is printed");
    w.run(&["touch", alias.join("reviews/widget").to_str().unwrap()]).ok();
    w.run(&["touch", w.root.join("reviews/widget").to_str().unwrap()]).ok();
}

#[test]
fn safety_7_2_swapping_a_folder_for_a_link_while_requests_run_gains_nothing() {
    let w = world();
    let outside = w.base.join("outside-dir");
    std::fs::create_dir_all(outside.join("img")).unwrap();
    std::fs::write(outside.join("index.html"), CANARY).unwrap();
    std::fs::write(outside.join("img/pic.png"), CANARY).unwrap();
    let h = std::sync::Arc::new(w.handler());
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (root, out2, stop2) = (w.root.clone(), outside.clone(), stop.clone());
    let swapper = std::thread::spawn(move || {
        let real = root.join("reviews/widget");
        let parked = root.join("reviews/widget-real");
        let mut swaps = 0u32;
        while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
            std::fs::rename(&real, &parked).unwrap();
            symlink(&out2, &real).unwrap();
            std::thread::yield_now();
            std::fs::remove_file(&real).unwrap();
            std::fs::rename(&parked, &real).unwrap();
            swaps += 1;
        }
        swaps
    });
    let until = Instant::now() + Duration::from_millis(1500);
    let (mut served, mut refused) = (0u32, 0u32);
    while Instant::now() < until {
        for path in ["/a/reviews/widget/", "/a/reviews/widget/img/pic.png", "/a/reviews/widget/index.html"] {
            let mut r = h.respond(&get(path));
            assert_no_canary(&mut r, path);
            if r.status == 200 {
                served += 1
            } else {
                refused += 1
            }
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let swaps = swapper.join().unwrap();
    assert!(
        swaps > 20 && served > 0 && refused > 0,
        "the race was exercised: {swaps} swaps, {served} served, {refused} refused"
    );
}

#[test]
fn safety_7_5_dns_rebinding_the_host_header_must_be_this_servers() {
    let w = world();
    let h = w.handler();
    let with_host = |host: Option<&str>| {
        let mut req = Request::get("/a/reviews/widget/");
        if let Some(v) = host {
            req = req.header("Host", v);
        }
        h.respond(&req)
    };
    let p = FAKE_PORT;
    for good in [format!("localhost:{p}"), format!("127.0.0.1:{p}"), format!("LOCALHOST:{p}"), format!("LocalHost:{p}")]
    {
        assert_eq!(with_host(Some(&good)).status, 200, "{good}");
    }
    let bad = [
        "evil.example".to_string(),
        format!("evil.example:{p}"),
        format!("localhost.evil.example:{p}"),
        format!("localhost.example:{p}"),
        format!("evillocalhost:{p}"),
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        format!("localhost:{}", p + 1),
        "localhost:80".to_string(),
        format!("127.0.0.2:{p}"),
        format!("0.0.0.0:{p}"),
        format!("[::1]:{p}"),
        format!("localhost:{p}:{p}"),
        format!("localhost:{p} "),
        format!("user@localhost:{p}"),
        format!("localhost:{p}/"),
        String::new(),
        format!("127.1:{p}"),
        format!("localhost.:{p}"),
    ];
    for host in bad.iter().map(|s| Some(s.as_str())).chain([None]) {
        let mut r = with_host(host);
        assert_eq!(r.status, 403, "{host:?}");
        let b = text(&mut r);
        assert!(!b.contains("Widget") && !b.contains("CANARY") && b.len() < 200, "{host:?}: a fixed body");
        assert_port_rules(&r, "403");
    }
    // Sent twice, even with one good value: refused.
    let twice = Request::get("/").header("Host", &format!("localhost:{p}")).header("Host", "evil.example");
    assert_eq!(h.respond(&twice).status, 403);
    // The check comes before routing: also for the list, the id and the reload route.
    for path in ["/", "/_/id", "/_/wait/reviews/widget?sig=x", "/_/check/frame", "/favicon.ico", "/nope"] {
        assert_eq!(h.respond(&Request::get(path).header("Host", "evil.example")).status, 403, "{path}");
    }
}

#[test]
fn safety_6_4_origin_rules_on_every_route_and_status() {
    let w = world();
    let h = w.handler();
    let app = w.handler_with(|o| {
        o.index = false;
        o.app_url = Some("http://127.0.0.1:5999".into());
    });
    let pages = [
        ("/a/reviews/widget/", 200),
        ("/a/reviews/widget", 301),
        ("/a/reviews/widget/app.js", 200),
        ("/a/reviews/widget/nope", 404),
        ("/a/reviews/widget/img/pic.png", 200),
        ("/a/nope/nope/", 404),
        ("/a/../x", 404),
        ("/a/reviews/widget/?check=measure", 200),
        ("/a/reviews/widget/?check=shot", 200),
        ("/a/reviews/widget/second.html", 200),
    ];
    for (path, status) in pages {
        let r = h.respond(&get(path));
        assert_eq!(r.status, status, "{path}");
        assert_page_class(&r, path);
    }
    let ranged = h.respond(&get("/a/reviews/widget/img/pic.png").header("Range", "bytes=2-4"));
    assert_eq!(ranged.status, 206);
    assert_page_class(&ranged, "206");
    let unmet = h.respond(&get("/a/reviews/widget/img/pic.png").header("Range", "bytes=99-"));
    assert_eq!(unmet.status, 416);
    assert_page_class(&unmet, "416");
    let own = [
        ("/", 200),
        ("/?q=widget", 200),
        ("/_/id", 200),
        ("/_/check/frame", 200),
        ("/_/check/frame?src=/a/x/y/&w=390", 200),
        ("/_/check/tick", 200),
        ("/favicon.ico", 204),
        ("/board", 404),
        ("/prs", 404),
        ("/library", 404),
        ("/settings", 404),
        ("/nope", 404),
        ("/api/x", 404),
        ("/api/rpc", 404),
        ("/api/send", 404),
        ("/api/artifacts", 404),
        ("/events/x", 404),
        ("/events/file", 404),
        ("/_app/pill.js", 404),
        ("/_thumb/reviews/widget.jpg", 404),
        ("/__check/frame", 404),
        ("/_/", 404),
        ("/_/wait/", 404),
        ("/_/wait/reviews", 404),
        ("/_/wait/../x?sig=1", 404),
    ];
    for (path, status) in own {
        let r = h.respond(&get(path));
        assert_eq!(r.status, status, "{path}");
        assert_port_rules(&r, path);
        let policy = csp(&r);
        // Every own answer is sandboxed but the frame page of `check`, which must keep this
        // server's origin: the pages it frames allow only that origin as a frame ancestor.
        let sandboxed = !path.starts_with("/_/check/frame");
        assert_eq!(policy.starts_with("sandbox allow-forms; default-src 'none'"), sandboxed, "{path}: {policy}");
        assert!(policy.contains("frame-ancestors 'none'"), "{path}: {policy}");
        assert!(!policy.contains("allow-same-origin"), "{path}: {policy}");
        assert_eq!(r.header("Cross-Origin-Resource-Policy"), Some("same-origin"), "{path}");
    }
    // Every method but GET and HEAD is 405, on every kind of route; a body is refused.
    for method in ["POST", "PUT", "DELETE", "OPTIONS", "PATCH", "TRACE", "CONNECT"] {
        for path in ["/", "/a/reviews/widget/", "/api/send", "/_/id"] {
            let r = h.respond(&Request::new(method, path).header("Host", &format!("localhost:{FAKE_PORT}")));
            assert_eq!(r.status, 405, "{method} {path}");
            assert_eq!(r.header("Allow"), Some("GET, HEAD"));
            assert_port_rules(&r, "405");
        }
    }
    for (name, value) in [("Content-Length", "5"), ("Transfer-Encoding", "chunked")] {
        let r = h.respond(&get("/a/reviews/widget/").header(name, value));
        assert_eq!(r.status, 400, "{name}");
        assert_port_rules(&r, "400");
    }
    assert_eq!(
        h.respond(&Request::new("HEAD", "/a/reviews/widget/").header("Host", &format!("localhost:{FAKE_PORT}"))).status,
        200
    );
    // A service worker script is refused in any mode.
    let sw = h.respond(&get("/a/reviews/widget/app.js").header("Service-Worker", "script"));
    assert_eq!(sw.status, 403);
    // Old app paths redirect only when herdd gave its address.
    for path in ["/board", "/prs", "/library", "/settings"] {
        let r = app.respond(&get(path));
        assert_eq!((r.status, r.header("Location")), (308, Some(format!("http://127.0.0.1:5999{path}").as_str())));
        assert_port_rules(&r, path);
    }
    let r = app.respond(&get("/"));
    assert_eq!((r.status, r.header("Location")), (308, Some("http://127.0.0.1:5999/")));
    assert_eq!(w.handler_with(|o| o.index = false).respond(&get("/")).status, 404);
    assert_eq!(app.respond(&get("/api/rpc")).status, 404, "no API route exists here, with or without an app address");
}

#[test]
fn safety_6_4_the_page_policy_names_only_the_artifacts_own_folder() {
    let w = World::with_config(
        "frame_ancestors = [\"http://127.0.0.1:4849\"]\n[pages]\nscripts = [\"https://cdn.example\"]\nstyles = [\"https://fonts.example\"]\nfonts = [\"https://fontfiles.example\"]\nimages = [\"https://img.example\"]\nconnect = []\n",
    );
    w.artifact("reviews", "widget", "<p>x</p>");
    let h = w.handler();
    let origin = format!("http://localhost:{FAKE_PORT}");
    let own = format!("{origin}/a/reviews/widget/");
    let r = h.respond(&get("/a/reviews/widget/"));
    let expect = format!(
        "sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads allow-forms; \
         default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' {own} https://cdn.example; \
         style-src 'unsafe-inline' {own} https://fonts.example; font-src {own} data: https://fontfiles.example; \
         img-src {own} {origin}/_/wait/reviews/widget data: blob: https://img.example; media-src {own} data: blob:; \
         connect-src {own}; frame-src {own}; worker-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'; \
         frame-ancestors {origin} http://127.0.0.1:4849"
    );
    assert_eq!(csp(&r), expect);
    assert!(!csp(&r).contains("'self'"), "an explicit address, not 'self'");
    assert_eq!(
        r.header("Permissions-Policy"),
        Some("camera=(), microphone=(), geolocation=(), usb=(), serial=(), hid=(), bluetooth=(), payment=()")
    );
    // The policy follows the Host the browser used.
    let r = h.respond(&Request::get("/a/reviews/widget/").header("Host", &format!("127.0.0.1:{FAKE_PORT}")));
    assert!(csp(&r).contains(&format!(
        "script-src 'unsafe-inline' 'unsafe-eval' http://127.0.0.1:{FAKE_PORT}/a/reviews/widget/ "
    )));
    // A path that names no artifact may load nothing at all.
    let r = h.respond(&get("/a/x"));
    assert!(csp(&r).ends_with(
        "default-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    ));
    // Empty lists: nothing outside the own folder.
    let offline = World::with_config("[pages]\nscripts = []\nstyles = []\nfonts = []\n");
    offline.artifact("plans", "x", "<p>x</p>");
    let policy = csp(&offline.handler().respond(&get("/a/plans/x/")));
    assert!(!policy.contains("https://"), "{policy}");
}

#[test]
fn r4_r5_r6_files_are_typed_by_the_table_streamed_and_ranged() {
    let w = world();
    let dir = w.root.join("reviews/widget");
    std::fs::write(dir.join("data.json"), "{}").unwrap();
    std::fs::write(dir.join("clip.mp4"), (0..=255u8).cycle().take(100_000).collect::<Vec<u8>>()).unwrap();
    std::fs::write(dir.join("noext"), "x").unwrap();
    let h = w.handler();
    let ctype = |p: &str| h.respond(&get(p)).header("Content-Type").unwrap().to_string();
    assert_eq!(ctype("/a/reviews/widget/app.js"), "text/javascript; charset=utf-8");
    assert_eq!(ctype("/a/reviews/widget/data.json"), "application/json; charset=utf-8");
    assert_eq!(ctype("/a/reviews/widget/img/pic.png"), "image/png");
    assert_eq!(ctype("/a/reviews/widget/noext"), "application/octet-stream");
    let mut whole = h.respond(&get("/a/reviews/widget/clip.mp4"));
    assert_eq!((whole.status, whole.header("Accept-Ranges"), whole.body_len()), (200, Some("bytes"), 100_000));
    assert!(matches!(whole.body, artifacts::serve::http::Body::File { .. }), "streamed from the open file");
    assert_eq!(body(&mut whole).len(), 100_000);
    let range = |spec: &str| h.respond(&get("/a/reviews/widget/img/pic.png").header("Range", spec));
    let mut r = range("bytes=2-5");
    assert_eq!(
        (r.status, r.header("Content-Range"), r.header("Accept-Ranges")),
        (206, Some("bytes 2-5/10"), Some("bytes"))
    );
    assert_eq!(body(&mut r), b"2345");
    let mut r = range("bytes=7-");
    assert_eq!(
        (r.header("Content-Range").map(str::to_string), body(&mut r)),
        (Some("bytes 7-9/10".to_string()), b"789".to_vec())
    );
    let mut r = range("bytes=-3");
    assert_eq!(
        (r.header("Content-Range").map(str::to_string), body(&mut r)),
        (Some("bytes 7-9/10".to_string()), b"789".to_vec())
    );
    let mut r = range("bytes=4-999");
    assert_eq!((r.status, body(&mut r)), (206, b"456789".to_vec()));
    let r = range("bytes=10-");
    assert_eq!((r.status, r.header("Content-Range")), (416, Some("bytes */10")));
    assert_eq!(range("bytes=0-1,4-5").status, 200, "one range only; anything else is the whole file");
    // Never for HTML.
    let mut html = h.respond(&get("/a/reviews/widget/").header("Range", "bytes=0-3"));
    assert_eq!(html.status, 200);
    assert!(text(&mut html).contains("<h1>Widget</h1>"));
}

#[test]
fn p1_p2_p3_p5_p6_what_the_server_does_to_a_page() {
    let w = World::new();
    let dir = w.artifact("plans", "bare", "<h1>no doctype</h1>");
    std::fs::write(dir.join("other.html"), "<p>another page</p>").unwrap();
    std::fs::write(
        dir.join("full.html"),
        "<!DOCTYPE html><html><head><title>t</title></head><body><p>x</p></body></html>",
    )
    .unwrap();
    std::fs::write(dir.join("latin.html"), b"<!doctype html><body>caf\xe9 \xff</body>").unwrap();
    let h = w.handler();
    let key = artifacts::Key::new("plans", "bare").unwrap();
    let reload = page::reload_script(&key, &h.token(&key));
    // Wrapped in v1's skeleton; the reload script stands before the skeleton's </body>.
    let normal = text(&mut h.respond(&get("/a/plans/bare/")));
    assert_eq!(normal, format!("{}<h1>no doctype</h1>{reload}{}", page::SKELETON_OPEN, page::SKELETON_CLOSE));
    assert!(!normal.contains("pill.js") && !normal.contains("/_app/"), "no herd bar inside a page");
    assert!(!normal.contains("EventSource"));
    // ?check=measure gets the measuring script only; any other value gets nothing.
    let measure = text(&mut h.respond(&get("/a/plans/bare/?check=measure")));
    assert!(measure.contains("__artifacts_measure") && !measure.contains("/_/wait/"));
    assert!(
        measure.starts_with(&format!("<!doctype html><html><head>{}", &page::MEASURE_JS[..40])),
        "early, so it hears blocked requests"
    );
    let shot = text(&mut h.respond(&get("/a/plans/bare/?check=shot")));
    assert_eq!(shot, format!("{}<h1>no doctype</h1>{}", page::SKELETON_OPEN, page::SKELETON_CLOSE));
    assert_eq!(text(&mut h.respond(&get("/a/plans/bare/?check=anything"))), shot);
    assert_eq!(text(&mut h.respond(&get("/a/plans/bare/?check="))), normal);
    // The same rules for every .html file, not only index.html.
    let other = text(&mut h.respond(&get("/a/plans/bare/other.html")));
    assert!(other.starts_with(page::SKELETON_OPEN) && other.contains("/_/wait/plans/bare?sig="));
    // A page with a doctype keeps its bytes; the script goes before its last </body>.
    let full = text(&mut h.respond(&get("/a/plans/bare/full.html")));
    assert_eq!(full, format!("<!DOCTYPE html><html><head><title>t</title></head><body><p>x</p>{reload}</body></html>"));
    // Bytes are spliced, not decoded: a page in another encoding keeps every byte.
    let latin = body(&mut h.respond(&get("/a/plans/bare/latin.html?check=shot")));
    assert_eq!(latin, b"<!doctype html><body>caf\xe9 \xff</body>");
    let latin = body(&mut h.respond(&get("/a/plans/bare/latin.html")));
    assert!(latin.starts_with(b"<!doctype html><body>caf\xe9 \xff<script>") && latin.ends_with(b"</script></body>"));
    // serve.reload = false and pages.skeleton = false switch the two off.
    let quiet = w.handler_with(|o| o.reload = false);
    assert_eq!(text(&mut quiet.respond(&get("/a/plans/bare/"))), shot);
    let plain = World::with_config("[pages]\nskeleton = false\n");
    plain.artifact("plans", "bare", "<h1>no doctype</h1>");
    assert_eq!(text(&mut plain.handler().respond(&get("/a/plans/bare/?check=shot"))), "<h1>no doctype</h1>");
}

#[test]
fn m14_a_page_over_the_limit_is_served_as_it_is() {
    let w = World::with_config("[limits]\nhtml_bytes = 1000\n");
    let big = format!("<p>{}</p>", "x".repeat(2000));
    w.artifact("plans", "big", &big);
    w.artifact("plans", "small", "<p>small</p>");
    let h = w.handler();
    let mut r = h.respond(&get("/a/plans/big/"));
    assert!(matches!(r.body, artifacts::serve::http::Body::File { .. }), "streamed, not held in memory");
    assert_eq!(text(&mut r), big, "nothing added: no skeleton, no script");
    assert_page_class(&r, "a big page");
    assert!(text(&mut h.respond(&get("/a/plans/small/"))).starts_with(page::SKELETON_OPEN));
}

#[test]
fn own_routes_id_frame_page_and_the_plain_list() {
    let w = world();
    w.run(&[
        "new",
        "misc",
        "xss",
        "--title",
        "<script>alert(1)</script>",
        "--description",
        "\"><img src=x onerror=alert(2)>",
    ])
    .ok();
    // One with a page (shown as a link) and one without (shown as plain text): both escaped.
    w.run(&["new", "misc", "xss-page", "--title", "<svg onload=alert(3)>", "--description", "<b>bold</b>"]).ok();
    std::fs::write(w.root.join("misc/xss-page/index.html"), "<p>x</p>").unwrap();
    let h = w.handler();
    // /_/id
    let id = text(&mut h.respond(&get("/_/id")));
    let store_id = w.store().store_id().unwrap();
    assert_eq!(id, format!("artifacts {} {store_id}\n", env!("CARGO_PKG_VERSION")));
    assert_eq!(store_id.len(), 16);
    assert_eq!(std::fs::read_to_string(w.state.join("store-id")).unwrap().trim(), store_id);
    // The frame page: fixed bytes whatever the query says, and its one script allowed by hash.
    let a = h.respond(&get("/_/check/frame"));
    let mut b =
        h.respond(&get("/_/check/frame?src=%22%3E%3Cscript%3Ealert(1)%3C/script%3E&w=1%22onload=x&h=9&mode=evil"));
    let frame = text(&mut b);
    assert_eq!(frame, page::frame_page(), "nothing from the request is written into the page");
    assert_eq!(a.body_len(), b.body_len());
    let policy = csp(&b);
    assert!(policy.contains(&format!("script-src 'sha256-{}'", page::frame_script_hash())), "{policy}");
    assert!(
        policy.contains(&format!("frame-src http://localhost:{FAKE_PORT}"))
            && !policy.contains("unsafe-inline' 'unsafe-eval")
    );
    assert!(frame.contains(&format!("<script>{}</script>", page::FRAME_JS)));
    // The tick picture the frame page loads to pause the browser's virtual time: held briefly,
    // readable only by this server's own pages, and the only picture the frame page may load.
    assert!(policy.contains(&format!("img-src http://localhost:{FAKE_PORT}/_/check/tick")), "{policy}");
    let start = Instant::now();
    let mut tick = h.respond(&get("/_/check/tick?n=3"));
    assert!(start.elapsed() >= Duration::from_millis(90));
    assert_eq!(
        (tick.status, tick.header("Content-Type"), tick.header("Cross-Origin-Resource-Policy")),
        (200, Some("image/gif"), Some("same-origin"))
    );
    assert!(body(&mut tick).starts_with(b"GIF89a"));
    // The list: server-rendered, no script, everything escaped.
    let mut r = h.respond(&get("/"));
    let list = text(&mut r);
    assert_eq!(r.header("Content-Type"), Some("text/html; charset=utf-8"));
    assert!(!list.contains("<script") && !list.contains("onerror=alert(2)>") && !list.contains("<img"), "{list}");
    assert!(list.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(list.contains("<a href=\"/a/misc/xss-page/\">&lt;svg onload=alert(3)&gt;</a>"));
    assert!(!list.contains("<svg") && !list.contains("<b>bold"));
    assert!(list.contains("<a href=\"/a/reviews/widget/\">Title of widget</a>"));
    assert!(list.contains("4 of 4 artifacts"));
    assert!(!csp(&r).contains("script-src"), "the list's policy allows no script at all");
    assert!(csp(&r).contains(&format!("form-action http://localhost:{FAKE_PORT}")));
    let filtered = text(&mut h.respond(&get("/?q=WIDGET")));
    assert!(filtered.contains("1 of 4 artifacts") && filtered.contains("value=\"WIDGET\""));
    let hostile = text(&mut h.respond(&get("/?q=%22%3E%3Cscript%3Ex%3C%2Fscript%3E")));
    assert!(!hostile.contains("<script>") && hostile.contains("value=\"&quot;&gt;&lt;script&gt;x&lt;/script&gt;\""));
    assert_eq!(h.respond(&get("/favicon.ico")).status, 204);
}

#[test]
fn safety_6_5_reload_signal_and_what_a_stranger_learns() {
    let w = world();
    let h = w.handler(); // hold 300 ms, look every 50 ms
    let key = artifacts::Key::new("reviews", "widget").unwrap();
    let wait = |path: &str, sig: &str| {
        let start = Instant::now();
        let r = h.respond(&get(&format!("/_/wait/{path}?sig={sig}")));
        (r, start.elapsed())
    };
    // A stranger's token: the same picture, at once, for a folder that exists and one that does not.
    let mut seen = Vec::new();
    for path in ["reviews/widget", "reviews/does-not-exist", "nope/nope", "plans/other"] {
        for sig in ["", "x", "0-0-0", "deadbeefdeadbeefdeadbeefdeadbeef-2-1"] {
            let (mut r, took) = wait(path, sig);
            assert!(took < Duration::from_millis(100), "{path} {sig}: answered at once, took {took:?}");
            assert_eq!(r.status, 200);
            let mut headers = r.headers.clone();
            headers.sort();
            seen.push((headers, body(&mut r)));
        }
    }
    assert!(seen.windows(2).all(|p| p[0] == p[1]), "every stranger gets the same bytes and headers");
    assert!(seen[0].1.starts_with(b"GIF89a"));
    let (r, _) = wait("reviews/widget", "x");
    assert_eq!(r.header("Content-Type"), Some("image/gif"));
    assert!(r.header("Cross-Origin-Resource-Policy").is_none(), "a sandboxed page must be able to load it");
    assert!(r.header("Access-Control-Allow-Origin").is_none());
    // The current token is held, then 204 when nothing changed.
    let token = h.token(&key);
    let (r, took) = wait("reviews/widget", &token);
    assert_eq!(r.status, 204);
    assert!(took >= Duration::from_millis(280), "held for the hold time, took {took:?}");
    // An old token (the right tag, an older signature): the picture at once.
    std::fs::write(w.root.join("reviews/widget/new-file.txt"), "x").unwrap();
    let (r, took) = wait("reviews/widget", &token);
    assert_eq!(r.status, 200);
    assert!(took < Duration::from_millis(100));
    // A change while the request is held: the picture, before the hold time is over.
    let long = w.handler_with(|o| o.hold = Duration::from_secs(20));
    let token = long.token(&key);
    let file = w.root.join("reviews/widget/app.js");
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        std::fs::write(file, "console.log(2) // changed").unwrap();
    });
    let start = Instant::now();
    let r = long.respond(&get(&format!("/_/wait/reviews/widget?sig={token}")));
    writer.join().unwrap();
    assert_eq!(r.status, 200);
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    assert_ne!(long.token(&key), token, "the token moved with the folder");
    // Dot folders are left out of the signature (as in v1).
    let before = long.token(&key);
    std::fs::write(w.root.join("reviews/widget/.hidden/z"), "z").unwrap();
    assert_eq!(long.token(&key), before);
    // A page's token belongs to its artifact. Taken from A's page (as a page could pass it on
    // by navigation or a popup), it tells nothing about any other name: an existing B and a
    // missing B get the same picture, at once, with a hold of 20 s.
    std::fs::create_dir_all(w.root.join("plans/other")).unwrap();
    std::fs::write(w.root.join("plans/other/meta.json"), "{\"title\": \"B\"}").unwrap();
    let from_a = long.token(&key);
    let (count_time, page_a) = from_a.split_once('-').map(|(t, rest)| (rest.to_string(), t.to_string())).unwrap();
    let mut answers = Vec::new();
    for b in ["plans/other", "plans/missing", "reviews/widget-2", "Reviews/Widget"] {
        for sig in [from_a.clone(), format!("{page_a}-0-0"), format!("{page_a}-{count_time}")] {
            let start = Instant::now();
            let mut r = long.respond(&get(&format!("/_/wait/{b}?sig={sig}")));
            let took = start.elapsed();
            assert!(took < Duration::from_millis(100), "{b} with A's token: answered at once, took {took:?}");
            let mut headers = r.headers.clone();
            headers.sort();
            answers.push((r.status, headers, body(&mut r)));
        }
    }
    assert!(answers.windows(2).all(|p| p[0] == p[1]), "an existing and a missing B get the same answer");
    assert_eq!(answers[0].0, 200);
    // A's own token for a folder that is gone: the picture at once (the page reloads to a 404).
    let gone = w.root.join("plans/gone");
    std::fs::create_dir_all(&gone).unwrap();
    std::fs::write(gone.join("meta.json"), "{}").unwrap();
    let gone_key = artifacts::Key::new("plans", "gone").unwrap();
    let token = long.token(&gone_key);
    std::fs::rename(&gone, w.base.join("moved-away")).unwrap();
    let start = Instant::now();
    assert_eq!(long.respond(&get(&format!("/_/wait/plans/gone?sig={token}"))).status, 200);
    assert!(start.elapsed() < Duration::from_millis(100));
    // The secret is per process: another server's token is a stranger's token.
    let other = w.handler();
    assert_ne!(other.token(&key).split('-').next(), h.token(&key).split('-').next());
    let (r, took) = wait("reviews/widget", &other.token(&key));
    assert_eq!(r.status, 200);
    assert!(took < Duration::from_millis(100));
}

#[test]
fn safety_7_6_a_path_over_4_kib_is_refused() {
    let w = world();
    let h = w.handler();
    let deep = w.root.join("reviews/widget").join("d".repeat(200));
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("f.txt"), "deep").unwrap();
    assert_eq!(h.respond(&get(&format!("/a/reviews/widget/{}/f.txt", "d".repeat(200)))).status, 200);
    let long = format!("/a/reviews/widget/{}/f.txt", "d".repeat(4100));
    assert_eq!(h.respond(&get(&long)).status, 404);
    assert_eq!(h.respond(&get(&format!("/?q={}", "x".repeat(5000)))).status, 200, "the limit is on the path");
}

//! What a real browser does with the content port. Optional: the
//! tests are marked `#[ignore]`, so `cargo test` counts them as ignored rather than passed; run
//! them with `ARTIFACTS_TEST_CHROME=<a Chromium-family browser> cargo test --test browser --
//! --ignored`. Without the variable an ignored run fails at once and says why.
//! The browser gets a profile inside the test's temporary folder; its home is the real one (see
//! `wrapper`).

mod common;
use artifacts::serve::{Options, Server};
use common::World;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

const NEEDS_CHROME: &str = "needs a browser: ARTIFACTS_TEST_CHROME=<path> cargo test --test browser -- --ignored";

fn chrome() -> Option<String> {
    match std::env::var("ARTIFACTS_TEST_CHROME") {
        Ok(p) if Path::new(&p).is_file() => Some(p),
        _ => panic!("{NEEDS_CHROME}"),
    }
}

/// The browser is started through a small script that gives it the real home folder back.
/// Measured here: Chrome on macOS with `HOME` pointing at an empty folder prints its result and
/// then hangs for ten seconds in its teardown. Its profile is still the temporary one.
fn wrapper(w: &World, chrome: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = w.base.join("browser.sh");
    let home = std::env::var("HOME").unwrap_or_default();
    let tmp = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
    std::fs::write(&path, format!("#!/bin/sh\nHOME='{home}' TMPDIR='{tmp}' exec '{chrome}' \"$@\"\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

fn setup(chrome: &str) -> (World, artifacts::serve::Running) {
    let w = World::with_config("[check]\nchrome = \"@CHROME@\"\n");
    let text = std::fs::read_to_string(&w.config_file).unwrap().replace("@CHROME@", &wrapper(&w, chrome));
    std::fs::write(&w.config_file, text).unwrap();
    let store = w.store();
    std::fs::create_dir_all(&w.root).unwrap();
    let mut opts = Options::from_config(store.config());
    opts.history = false;
    let running = Server::bind(&store, opts).unwrap().spawn();
    (w, running)
}

/// `--dump-dom` of one address, with the browser's profile inside the test folder (its home is
/// the real one; see `wrapper`).
fn dump(w: &World, chrome: &str, url: &str, budget_ms: u32) -> String {
    let profile = artifacts::check::Profile::new("artifacts-browsertest-").unwrap();
    let mut cmd = artifacts::check::browser(Path::new(&wrapper(w, chrome)), profile.path(), budget_ms);
    cmd.arg("--window-size=900,700").arg("--dump-dom").arg(url);
    cmd.env_clear().envs(w.env_pairs()).current_dir(&w.base);
    artifacts::exec::run(&mut cmd, Duration::from_secs(90)).unwrap().stdout_text()
}

fn result_of(dom: &str) -> Value {
    let start = dom.find("<pre id=\"result\">").unwrap_or_else(|| panic!("no result in {dom}")) + 17;
    let end = start + dom[start..].find("</pre>").unwrap();
    serde_json::from_str(&dom[start..end].replace("&quot;", "\"").replace("&amp;", "&")).unwrap()
}

const PROBE: &str = r#"<!doctype html><html><head><title>probe</title>
<link rel="stylesheet" href="style.css">
<script src="own.js"></script>
<script src="/a/plans/other/other.js"></script>
</head><body><p id="styled">probe</p><pre id="result"></pre><script>
var out={origin:self.origin,own:typeof ownLoaded,other:typeof otherLoaded};
try{localStorage.setItem('a','b');out.storage='ok'}catch(e){out.storage=e.name}
try{document.cookie='a=b';out.cookie='ok:'+document.cookie}catch(e){out.cookie=e.name}
try{new EventSource('/_/id');out.eventsource='made'}catch(e){out.eventsource=e.name}
function img(src,key){return new Promise(function(done){var i=new Image();i.onload=function(){out[key]='loaded';done()};i.onerror=function(){out[key]='failed';done()};i.src=src})}
function get(url,key){return fetch(url).then(function(){out[key]='ok'},function(){out[key]='failed'})}
Promise.all([img('pic.png','ownImage'),img('/a/plans/other/pic.png','otherImage'),get('data.json','ownFetch'),get('/_/id','idFetch'),get('/','listFetch'),
  import('./mod.js').then(function(){out.module='ok'},function(){out.module='failed'})]).then(function(){
  out.styled=getComputedStyle(document.getElementById('styled')).color;
  document.getElementById('result').textContent=JSON.stringify(out)});
</script></body></html>"#;

/// A 1 by 1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49,
    0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x56, 0xc7, 0x2f,
    0x0d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

#[test]
#[ignore = "needs a browser: set ARTIFACTS_TEST_CHROME and pass --ignored"]
fn a_sandboxed_page_reaches_its_own_folder_and_nothing_else() {
    let Some(chrome) = chrome() else { return };
    let (w, running) = setup(&chrome);
    let dir = w.artifact("plans", "probe", PROBE);
    std::fs::write(dir.join("style.css"), "#styled{color:rgb(1, 2, 3)}").unwrap();
    std::fs::write(dir.join("own.js"), "var ownLoaded=1;").unwrap();
    std::fs::write(dir.join("mod.js"), "export const x=1;").unwrap();
    std::fs::write(dir.join("data.json"), "{}").unwrap();
    std::fs::write(dir.join("pic.png"), PNG).unwrap();
    let other = w.artifact("plans", "other", "<p>other</p>");
    std::fs::write(other.join("other.js"), "var otherLoaded=1;").unwrap();
    std::fs::write(other.join("pic.png"), PNG).unwrap();
    let dom = dump(&w, &chrome, &format!("http://localhost:{}/a/plans/probe/?check=shot", w.port), 4000);
    let r = result_of(&dom);
    eprintln!("sandbox probe: {r}");
    assert_eq!(r["origin"], "null", "an opaque origin");
    assert_eq!(r["storage"], "SecurityError");
    assert_eq!(r["cookie"], "SecurityError");
    // Its own folder: stylesheet, classic script and picture load.
    assert_eq!(r["own"], "number");
    assert_eq!(r["ownImage"], "loaded");
    assert_eq!(r["styled"], "rgb(1, 2, 3)");
    // Another artifact's files: blocked by the path-scoped rules.
    assert_eq!(r["other"], "undefined", "another artifact's script must not run");
    assert_eq!(r["otherImage"], "failed", "another artifact's picture must not load");
    // The cost of the sandbox, and what it cannot read.
    assert_eq!(r["ownFetch"], "failed");
    assert_eq!(r["module"], "failed");
    assert_eq!(r["idFetch"], "failed", "the page cannot read /_/id");
    assert_eq!(r["listFetch"], "failed", "the page cannot read the list");
    running.stop();
}

#[test]
#[ignore = "needs a browser: set ARTIFACTS_TEST_CHROME and pass --ignored"]
fn check_measures_a_real_page_and_reports_what_the_policy_blocked() {
    let Some(chrome) = chrome() else { return };
    let (w, running) = setup(&chrome);
    w.artifact("plans", "fine", "<!doctype html><html><head><title>Fine page</title><style>body{margin:0;background:rgb(200,30,30)}@media (prefers-color-scheme: dark){body{background:rgb(20,30,200)}}</style></head><body><h1>Fine</h1><p>text</p></body></html>");
    let start = std::time::Instant::now();
    let out = w.run(&["check", "plans/fine"]).ok().json();
    eprintln!("check of a fine page, four views, took {:?}: {out}", start.elapsed());
    assert_eq!(out["problems"], serde_json::json!([]));
    let views = out["views"].as_array().unwrap();
    assert_eq!(views.len(), 4);
    let widths: Vec<i64> = views.iter().map(|v| v["width"].as_i64().unwrap()).collect();
    assert_eq!(widths, [1440, 1440, 390, 390], "the frame gives each view its real width");
    for v in views {
        assert_eq!(v["title"], "Fine page");
        assert!(Path::new(v["screenshot"].as_str().unwrap()).is_file());
    }
    // The pictures show the page itself, in the scheme that was asked for, cropped to the frame.
    let first_pixel = |view: &Value| {
        let decoder = png::Decoder::new(std::io::BufReader::new(
            std::fs::File::open(view["screenshot"].as_str().unwrap()).unwrap(),
        ));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        (info.width, [buf[0], buf[1], buf[2]])
    };
    assert_eq!(first_pixel(&views[0]), (1440, [200, 30, 30]), "desktop-light");
    assert_eq!(first_pixel(&views[1]), (1440, [20, 30, 200]), "desktop-dark");
    assert_eq!(first_pixel(&views[2]), (390, [200, 30, 30]), "phone-light, cropped to the frame");
    assert_eq!(first_pixel(&views[3]), (390, [20, 30, 200]), "phone-dark");
    // A page the sandbox breaks, and one that is too wide.
    w.artifact("plans", "broken", "<!doctype html><title>B</title><body><img src=\"https://tracker.example.invalid/p.gif\"><script src=\"/a/plans/fine/x.js\"></script><div style=\"width:900px\">wide</div></body>");
    let out = w.run(&["check", "plans/broken", "--view", "phone", "--scheme", "light"]).ok().json();
    eprintln!("check of a broken page: {out}");
    let problems: Vec<&str> = out["problems"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
    assert!(
        problems
            .iter()
            .any(|p| p.contains("blocked by the page policy: img-src") && p.contains("tracker.example.invalid")),
        "{problems:?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.contains("blocked by the page policy: script-src") && p.contains("/a/plans/fine/x.js")),
        "{problems:?}"
    );
    assert!(problems.iter().any(|p| p.contains("scrolls sideways")), "{problems:?}");
    assert!(problems.iter().any(|p| p.contains("sticks out: div")), "{problems:?}");
    running.stop();
}

#[test]
#[ignore = "needs a browser: set ARTIFACTS_TEST_CHROME and pass --ignored"]
fn an_open_page_reloads_when_its_folder_changes() {
    let Some(chrome) = chrome() else { return };
    // A short hold: a headless run only ends when no request is pending, and the reload script
    // keeps one pending for as long as the server holds it.
    let w = World::new();
    let store = w.store();
    std::fs::create_dir_all(&w.root).unwrap();
    let mut opts = Options::from_config(store.config());
    opts.history = false;
    opts.hold = Duration::from_secs(1);
    opts.poll = Duration::from_millis(200);
    let running = Server::bind(&store, opts).unwrap().spawn();
    let how = "<script>document.getElementById('how').textContent=performance.getEntriesByType('navigation')[0].type</script>";
    let dir = w.artifact(
        "plans",
        "live",
        &format!("<!doctype html><title>live</title><body><p id=\"v\">version-one</p><p id=\"how\"></p>{how}</body>"),
    );
    let file = dir.join("index.html");
    let second =
        format!("<!doctype html><title>live</title><body><p id=\"v\">version-two</p><p id=\"how\"></p>{how}</body>");
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(4000));
        std::fs::write(file, second).unwrap();
    });
    let dom = dump(&w, &chrome, &format!("http://localhost:{}/a/plans/live/", w.port), 30000);
    writer.join().unwrap();
    assert!(dom.contains("version-two") && !dom.contains("version-one"), "the open page shows the new content: {dom}");
    assert!(
        dom.contains("<p id=\"how\">reload</p>"),
        "and it got there by reloading itself, not by a first load: {dom}"
    );
    running.stop();
}

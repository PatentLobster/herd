//! `artifacts check` and the thumbnails, against a fake browser: a shell script that records
//! its arguments, prints a document with a canned measurement for `--dump-dom` and copies a
//! prepared picture for `--screenshot`. What a real browser does is in `tests/browser.rs`.

mod common;
use artifacts::serve::{Options, Server};
use artifacts::thumbs::{Look, Shot, Thumbs};
use artifacts::Key;
use common::World;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Fake {
    dir: PathBuf,
    program: PathBuf,
}

impl Fake {
    fn new(w: &World) -> Fake {
        let dir = w.base.join("fake-browser");
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("chromium");
        let script = format!(
            "#!/bin/sh\ndir={dir:?}\nprintf '%s\\n' \"$*\" >> \"$dir/args.log\"\nps -o nice= -p $$ >> \"$dir/nice.log\"\nshot=''\ndump=0\n\
             for a in \"$@\"; do case \"$a\" in\n  --dump-dom) dump=1;;\n  --screenshot=*) shot=\"${{a#--screenshot=}}\";;\n\
             \x20 --user-data-dir=*) mkdir -p \"${{a#--user-data-dir=}}/Default\"; echo x > \"${{a#--user-data-dir=}}/Default/Cookies\";;\nesac; done\n\
             if [ $dump = 1 ] && [ -f \"$dir/measure.json\" ]; then\n  printf '<html><body><iframe id=\"f\"></iframe><script type=\"application/json\" id=\"__artifacts_measure\">'\n\
             \x20 cat \"$dir/measure.json\"\n  printf '</script></body></html>'\nfi\n\
             if [ -n \"$shot\" ] && [ -f \"$dir/shot.png\" ]; then cp \"$dir/shot.png\" \"$shot\"; fi\n"
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        Fake { dir, program }
    }

    fn measure(&self, v: Value) {
        std::fs::write(self.dir.join("measure.json"), v.to_string()).unwrap();
    }

    /// A picture `width` by `height`: every row holds its own number, the right part past
    /// `frame` columns is the grey strip beside a framed view.
    fn shot(&self, width: u32, height: u32, frame: u32) {
        let file = std::fs::File::create(self.dir.join("shot.png")).unwrap();
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), width, height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        let mut data = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            for x in 0..width {
                if x < frame {
                    data.extend_from_slice(&[(y % 256) as u8, (y / 256) as u8, 7]);
                } else {
                    data.extend_from_slice(&[0x7f, 0x7f, 0x7f]);
                }
            }
        }
        writer.write_image_data(&data).unwrap();
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("args.log")).unwrap_or_default().lines().map(str::to_string).collect()
    }
}

/// Width, height, the first pixel of each row, and whether any pixel is the grey of the strip
/// beside a framed view.
fn read_png_all(path: &Path) -> (u32, u32, Vec<[u8; 3]>, bool) {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    let row = info.line_size;
    let firsts = (0..info.height as usize).map(|y| [buf[y * row], buf[y * row + 1], buf[y * row + 2]]).collect();
    let grey = buf[..info.buffer_size()].chunks(3).any(|p| p == [0x7f, 0x7f, 0x7f]);
    (info.width, info.height, firsts, grey)
}

fn read_png(path: &Path) -> (u32, u32, Vec<[u8; 3]>) {
    let (w, h, rows, _) = read_png_all(path);
    (w, h, rows)
}

/// A world whose config names the fake browser, with this store's server on the configured port.
fn setup(extra: &str) -> (World, Fake, artifacts::serve::Running) {
    let w = World::with_config(&format!("{extra}\n[check]\nchrome = \"@CHROME@\"\n"));
    let fake = Fake::new(&w);
    let text = std::fs::read_to_string(&w.config_file).unwrap().replace("@CHROME@", fake.program.to_str().unwrap());
    std::fs::write(&w.config_file, text).unwrap();
    w.artifact("plans", "x", "<!doctype html><title>X</title><p>x</p>");
    let store = w.store();
    let mut opts = Options::from_config(store.config());
    opts.history = false;
    let running = Server::bind(&store, opts).unwrap().spawn();
    assert_eq!(running.port(), w.port);
    (w, fake, running)
}

fn good() -> Value {
    json!({"width": 390, "scrollWidth": 390, "height": 3300, "dark": false, "overflow": [], "fontsFailed": [], "title": "X", "blocked": []})
}

#[test]
fn c1_c6_c7_c8_c13_check_runs_every_view_through_the_frame_page() {
    let (w, fake, running) = setup("");
    fake.measure(good());
    fake.shot(500, 3300, 390);
    let out_dir = w.state.join("checks/plans__x");
    std::fs::create_dir_all(&out_dir).unwrap();
    // What a former run wrote is removed file by file; anything else in the folder stays.
    std::fs::write(out_dir.join("desktop-light-9.png"), "old tile").unwrap();
    std::fs::write(out_dir.join("phone-dark.png"), "old shot").unwrap();
    std::fs::write(out_dir.join("notes.txt"), "mine").unwrap();
    std::fs::create_dir_all(out_dir.join("keep-dir")).unwrap();

    let r = w.run(&["check", "plans/x"]);
    r.ok(); // exit 0 also with problems
    let out: Value = serde_json::from_str(&r.stdout).unwrap();
    assert!(r.stdout.starts_with("{\n  \"url\": "), "indent 2, as v1 printed it");
    assert_eq!(out.as_object().unwrap().keys().collect::<Vec<_>>(), ["url", "dir", "problems", "views"]);
    assert_eq!(out["url"], format!("http://localhost:{}/a/plans/x/", w.port));
    assert_eq!(out["dir"], json!(out_dir));
    let views = out["views"].as_array().unwrap();
    assert_eq!(
        views.iter().map(|v| v["view"].as_str().unwrap()).collect::<Vec<_>>(),
        ["desktop-light", "desktop-dark", "phone-light", "phone-dark"]
    );
    assert_eq!(
        views[0].as_object().unwrap().keys().collect::<Vec<_>>(),
        ["view", "width", "height", "title", "screenshot", "tiles"]
    );
    assert_eq!(
        (views[2]["width"].clone(), views[2]["height"].clone(), views[2]["title"].clone()),
        (json!(390), json!(3300), json!("X"))
    );
    // The fake says "light" every time, so the dark runs report that the scheme was not applied.
    assert_eq!(
        out["problems"],
        json!([
            "desktop-dark: the browser did not apply the dark scheme",
            "phone-dark: the browser did not apply the dark scheme"
        ])
    );

    // The flags, the window sizes, the scheme setting, and the frame page for every view.
    let calls = fake.calls();
    assert_eq!(calls.len(), 8, "a measuring run and a screenshot run per view and scheme");
    let base = format!("http://localhost:{}/_/check/frame?src=%2Fa%2Fplans%2Fx%2F", w.port);
    for call in &calls {
        assert!(call.starts_with("--headless=new --disable-gpu --hide-scrollbars --no-first-run --no-default-browser-check --user-data-dir="), "{call}");
        assert!(call.contains(" --virtual-time-budget=8000 "), "{call}");
        assert!(call.contains(&base), "every view goes through the frame page: {call}");
    }
    assert!(
        calls[0].contains("--window-size=1440,900 --blink-settings=preferredColorScheme=1 --dump-dom")
            && calls[0].ends_with("&w=1440&mode=measure&h=844"),
        "{}",
        calls[0]
    );
    assert!(
        calls[1].contains("--window-size=1440,3300 --blink-settings=preferredColorScheme=1 --screenshot=")
            && calls[1].ends_with("&w=1440&mode=shot&h=3300"),
        "{}",
        calls[1]
    );
    assert!(calls[2].contains("preferredColorScheme=0"));
    assert!(
        calls[4].contains("--window-size=500,900") && calls[4].ends_with("&w=390&mode=measure&h=844"),
        "a 390 px view in a 500 px window: {}",
        calls[4]
    );
    assert!(calls[5].contains("--window-size=500,3300") && calls[5].ends_with("&w=390&mode=shot&h=3300"));
    // The profile was under the temp folder and is gone.
    let profile = calls[0].split("--user-data-dir=").nth(1).unwrap().split(' ').next().unwrap();
    assert!(
        profile.starts_with(w.base.join("tmp").to_str().unwrap()) && profile.contains("artifacts-check-"),
        "{profile}"
    );
    assert!(!Path::new(profile).exists());
    assert_eq!(std::fs::read_dir(w.base.join("tmp")).unwrap().count(), 0);

    // Cropped to the frame's width and cut into tiles, in the program.
    let phone = &views[2];
    let shot = PathBuf::from(phone["screenshot"].as_str().unwrap());
    assert_eq!(shot, out_dir.join("phone-light.png"));
    let (width, height, rows, grey) = read_png_all(&shot);
    assert_eq!((width, height, grey), (390, 3300, false), "the grey strip beside the frame is cropped away");
    assert_eq!(rows[3299], [(3299 % 256) as u8, (3299 / 256) as u8, 7]);
    let tiles: Vec<PathBuf> =
        phone["tiles"].as_array().unwrap().iter().map(|t| PathBuf::from(t.as_str().unwrap())).collect();
    assert_eq!(
        tiles,
        [out_dir.join("phone-light-1.png"), out_dir.join("phone-light-2.png"), out_dir.join("phone-light-3.png")]
    );
    let sizes: Vec<(u32, u32)> = tiles
        .iter()
        .map(|t| {
            let (w, h, _) = read_png(t);
            (w, h)
        })
        .collect();
    assert_eq!(sizes, [(390, 1600), (390, 1600), (390, 100)], "phone tiles are 1600 px");
    assert!(tiles.iter().all(|t| !read_png_all(t).3), "no tile holds the grey strip");
    let (_, _, second) = read_png(&tiles[1]);
    assert_eq!(second[0], [(1600 % 256) as u8, (1600 / 256) as u8, 7], "the second tile starts at row 1600");
    let desktop_tiles = views[0]["tiles"].as_array().unwrap();
    assert_eq!(desktop_tiles.len(), 3, "desktop tiles are 1400 px: 1400 + 1400 + 500");
    assert_eq!(read_png(Path::new(desktop_tiles[2].as_str().unwrap())).1, 500);
    // Again: old results gone, other files untouched.
    assert!(!out_dir.join("desktop-light-9.png").exists());
    assert_ne!(std::fs::read(out_dir.join("phone-dark.png")).unwrap(), b"old shot");
    assert_eq!(std::fs::read_to_string(out_dir.join("notes.txt")).unwrap(), "mine");
    assert!(out_dir.join("keep-dir").is_dir());

    // --view and --scheme narrow the run; --json wraps the same data.
    let one = w.run(&["check", "plans/x", "--view", "phone", "--scheme", "light", "--json"]).ok().json();
    assert_eq!(one["result"]["views"].as_array().unwrap().len(), 1);
    assert_eq!(one["result"]["problems"], json!([]));
    assert_eq!(
        w.run(&["check", "plans/x", "--view", "all", "--scheme", "dark"]).ok().json()["views"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    running.stop();
}

#[test]
fn c9_c10_c12_problems_are_reported() {
    let (w, fake, running) = setup("[limits]\ncheck_max_height = 2000\n");
    fake.shot(500, 2000, 390);
    fake.measure(json!({"width": 390, "scrollWidth": 640, "height": 5000, "dark": true,
        "overflow": ["table.wide \"Q1 Q2\" (right edge 640px)", "img#hero (right edge 500px)"],
        "fontsFailed": ["Inter", "Inter", "Fancy"], "title": "T",
        "blocked": ["connect-src http://localhost/a/plans/x/data.json", "img-src https://tracker.example/p.gif"]}));
    let out = w.run(&["check", "plans/x", "--view", "phone", "--scheme", "light"]).ok().json();
    assert_eq!(
        out["problems"],
        json!([
            "phone-light: blocked by the page policy: connect-src http://localhost/a/plans/x/data.json",
            "phone-light: blocked by the page policy: img-src https://tracker.example/p.gif",
            "phone-light: fonts failed to load: Fancy, Inter",
            "phone-light: screenshot stops at 2000px of 5000px; the rest of the page was not captured",
            "phone-light: sticks out: img#hero (right edge 500px)",
            "phone-light: sticks out: table.wide \"Q1 Q2\" (right edge 640px)",
            "phone-light: the browser did not apply the light scheme",
            "phone-light: the page scrolls sideways (640px wide in a 390px viewport)",
        ])
    );
    assert_eq!(out["views"][0]["height"], 5000, "the page's own height is reported");
    assert!(fake.calls().last().unwrap().contains("--window-size=500,2000"), "the screenshot stops at the limit");
    // A short page still gets a 400 px window.
    fake.measure(json!({"width": 390, "scrollWidth": 390, "height": 120, "dark": false, "overflow": [], "fontsFailed": [], "title": "T"}));
    w.run(&["check", "plans/x", "--view", "phone", "--scheme", "light"]).ok();
    assert!(fake.calls().last().unwrap().contains("--window-size=500,400"));
    // No measurement: the page did not finish loading, and no screenshot is taken.
    std::fs::remove_file(fake.dir.join("measure.json")).unwrap();
    let before = fake.calls().len();
    let out = w.run(&["check", "plans/x", "--view", "desktop"]).ok().json();
    assert_eq!(
        out["problems"],
        json!([
            "desktop-dark: the page did not finish loading (no measurement)",
            "desktop-light: the page did not finish loading (no measurement)"
        ])
    );
    assert_eq!(out["views"], json!([]));
    assert_eq!(fake.calls().len(), before + 2);
    running.stop();
}

#[test]
fn c2_c3_check_asks_the_server_who_it_is_first() {
    let (w, fake, running) = setup("");
    fake.measure(good());
    w.run(&["check", "plans/missing", "--json"]).fails(6, "not_found");
    running.stop();
    // No server: exit 1 with the hint, not "the page did not finish loading".
    let r = w.run(&["check", "plans/x", "--json"]);
    r.fails(1, "server_down");
    assert_eq!(r.json()["error"]["hint"], "start it with `artifacts serve`");
    assert!(fake.calls().is_empty(), "the browser was not started");
    // Something else on the port.
    let other = std::net::TcpListener::bind(("127.0.0.1", w.port)).unwrap();
    let answer = std::thread::spawn(move || {
        use std::io::{Read, Write};
        if let Ok((mut s, _)) = other.accept() {
            let _ = s.read(&mut [0u8; 512]);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello");
        }
    });
    let r = w.run(&["check", "plans/x", "--json"]);
    r.fails(1, "server_down");
    assert!(r.stderr.contains("not `artifacts`"), "{}", r.stderr);
    answer.join().unwrap();
    // Another store's server on the port.
    let stranger = World::new();
    std::fs::write(
        &stranger.config_file,
        std::fs::read_to_string(&stranger.config_file)
            .unwrap()
            .replace(&format!("port = {}", stranger.port), &format!("port = {}", w.port)),
    )
    .unwrap();
    let store = stranger.store();
    let mut opts = Options::from_config(store.config());
    opts.history = false;
    let theirs = Server::bind(&store, opts).unwrap().spawn();
    let r = w.run(&["check", "plans/x", "--json"]);
    r.fails(1, "server_down");
    assert!(r.stderr.contains("another store"), "{}", r.stderr);
    theirs.stop();
    // The configured browser comes first; ARTIFACTS_CHROME sets the same key.
    let cfg = w.config();
    assert_eq!(artifacts::check::find_chrome(&cfg).unwrap(), fake.program);
    let second = fake.dir.join("second-browser");
    std::fs::copy(&fake.program, &second).unwrap();
    let mut with_env = World::new();
    with_env.set_env("ARTIFACTS_CHROME", second.to_str().unwrap());
    assert_eq!(artifacts::check::find_chrome(&with_env.config()).unwrap(), second);
    // With none configured the known places and PATH are tried. Whether a real browser is
    // installed is a fact of the machine, so only the no-browser case is asserted when none is.
    let mut bare = World::new();
    bare.set_env("PATH", fake.dir.to_str().unwrap());
    let found = artifacts::check::find_chrome(&bare.config());
    let installed = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ]
    .iter()
    .find(|p| Path::new(p).is_file());
    match installed {
        Some(app) => assert_eq!(found.unwrap(), Path::new(app), "an application path comes before PATH"),
        None => assert_eq!(found.unwrap(), fake.program, "found as `chromium` on PATH"),
    }
    bare.set_env("PATH", "/nonexistent");
    if installed.is_none() {
        assert!(artifacts::check::find_chrome(&bare.config()).is_none());
    }
}

#[test]
fn k1_k2_k3_k5_thumbnails_are_made_on_demand_by_one_worker() {
    let (w, fake, running) = setup("");
    fake.shot(640, 400, 640);
    let store = w.store();
    let thumbs = Thumbs::new(&store);
    let key = Key::new("plans", "x").unwrap();
    let wait = |thumbs: &Thumbs| {
        let until = Instant::now() + Duration::from_secs(20);
        while thumbs.pending() > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(thumbs.pending(), 0);
    };
    assert_eq!(thumbs.file(&key), w.state.join("thumbs/plans__x.png"));
    assert_eq!(thumbs.get(&key), None, "no picture yet; one is queued");
    thumbs.get(&key);
    wait(&thumbs);
    let file = thumbs.get(&key).expect("the picture is there now");
    assert_eq!(read_png(&file).0, 640);
    assert!(!thumbs.is_stale(&key));
    let calls = fake.calls();
    assert_eq!(calls.len(), 1, "asked for twice while pending: made once");
    // A half-scale 1280 by 800 window, on ?check=shot, written by the browser itself.
    assert!(calls[0].contains("--window-size=1280,800 --force-device-scale-factor=0.5 --screenshot="), "{}", calls[0]);
    assert!(calls[0].contains("--virtual-time-budget=5000"));
    assert!(calls[0].ends_with(&format!("http://localhost:{}/a/plans/x/?check=shot", w.port)));
    assert_eq!(std::fs::read_dir(w.base.join("tmp")).unwrap().count(), 0, "the profile folder is gone");
    thumbs.get(&key);
    wait(&thumbs);
    assert_eq!(fake.calls().len(), 1, "fresh: not made again");
    // The browser runs at low priority.
    let nice = std::fs::read_to_string(fake.dir.join("nice.log")).unwrap();
    let nice: Vec<i32> = nice.lines().map(|l| l.trim().parse().unwrap()).collect();
    assert!(!nice.is_empty() && nice.iter().all(|n| *n >= 10), "niceness of the thumbnail browser: {nice:?}");
    // The folder changes: the old picture is still handed out, and a new one is made.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(w.root.join("plans/x/index.html"), "<p>changed</p>").unwrap();
    assert!(thumbs.is_stale(&key));
    assert_eq!(thumbs.get(&key), Some(file.clone()));
    wait(&thumbs);
    assert_eq!(fake.calls().len(), 2);
    // A page whose thumbnail failed is not tried again until it changes.
    w.artifact("plans", "broken", "<p>b</p>");
    let broken = Key::new("plans", "broken").unwrap();
    std::fs::remove_file(fake.dir.join("shot.png")).unwrap();
    assert_eq!(thumbs.get(&broken), None);
    wait(&thumbs);
    assert_eq!(fake.calls().len(), 3);
    for _ in 0..3 {
        assert_eq!(thumbs.get(&broken), None);
        wait(&thumbs);
    }
    assert_eq!(fake.calls().len(), 3, "not tried again");
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(w.root.join("plans/broken/index.html"), "<p>fixed</p>").unwrap();
    thumbs.get(&broken);
    wait(&thumbs);
    assert_eq!(fake.calls().len(), 4, "tried again after the page changed");
    assert_eq!(thumbs.get(&Key::new("plans", "nope").unwrap()), None);
    running.stop();
}

#[test]
fn k6_look_gives_a_library_view_the_version_and_what_is_happening() {
    let (w, fake, running) = setup("");
    fake.shot(640, 400, 640);
    let store = w.store();
    let thumbs = Thumbs::new(&store);
    let key = Key::new("plans", "x").unwrap();
    let wait = |thumbs: &Thumbs| {
        let until = Instant::now() + Duration::from_secs(20);
        while thumbs.pending() > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(thumbs.pending(), 0);
    };
    // No picture yet: one is queued and the look says so.
    assert_eq!(thumbs.look(&key), Look { version: None, shot: Shot::Making });
    wait(&thumbs);
    let ready = thumbs.look(&key);
    assert_eq!(ready.shot, Shot::Ready);
    let modified = std::fs::metadata(thumbs.file(&key)).unwrap().modified().unwrap();
    let ms = modified.duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    assert_eq!(ready.version, Some(ms), "the version is the picture's file time");
    // Reading it for a server: a PNG within the limit, a regular file only.
    let bytes = thumbs.read(&key, 1 << 20).expect("the picture");
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(thumbs.read(&key, 10), None, "over the limit");
    let dir = w.state.join("thumbs");
    std::fs::write(dir.join("plans__text.png"), "<script>alert(1)</script>").unwrap();
    assert_eq!(thumbs.read(&Key::new("plans", "text").unwrap(), 1 << 20), None, "not a PNG");
    std::os::unix::fs::symlink(dir.join("plans__x.png"), dir.join("plans__link.png")).unwrap();
    assert_eq!(thumbs.read(&Key::new("plans", "link").unwrap(), 1 << 20), None, "a link");
    assert_eq!(thumbs.read(&Key::new("plans", "none").unwrap(), 1 << 20), None, "no picture");
    // The folder changes: the old picture's version stays while the new one is made.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(w.root.join("plans/x/index.html"), "<p>changed</p>").unwrap();
    assert_eq!(thumbs.look(&key), Look { version: Some(ms), shot: Shot::Making });
    wait(&thumbs);
    assert_eq!(fake.calls().len(), 2);
    // A file dated in the future keeps the folder newer than any picture: made once, not again.
    let later = std::time::SystemTime::now() + Duration::from_secs(3600);
    std::fs::File::options().write(true).open(w.root.join("plans/x/index.html")).unwrap().set_modified(later).unwrap();
    thumbs.look(&key);
    wait(&thumbs);
    assert_eq!(fake.calls().len(), 3);
    for _ in 0..3 {
        assert_eq!(thumbs.look(&key).shot, Shot::Ready);
        wait(&thumbs);
    }
    assert_eq!(fake.calls().len(), 3, "not made again for the same folder time");
    // A failure: no picture, failed, and not tried again until the folder changes.
    w.artifact("plans", "broken", "<p>b</p>");
    let broken = Key::new("plans", "broken").unwrap();
    std::fs::remove_file(fake.dir.join("shot.png")).unwrap();
    thumbs.look(&broken);
    wait(&thumbs);
    assert_eq!(thumbs.look(&broken), Look { version: None, shot: Shot::Failed });
    assert_eq!(fake.calls().len(), 4);
    // A folder that is not there: failed, and nothing is made.
    assert_eq!(thumbs.look(&Key::new("plans", "nope").unwrap()), Look { version: None, shot: Shot::Failed });
    assert_eq!(fake.calls().len(), 4);
    running.stop();
}

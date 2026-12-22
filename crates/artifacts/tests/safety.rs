//! Safety rules that are about the whole crate rather than one request: nothing is written
//! outside the root, nothing is deleted, the only listener is on loopback, and nothing here can
//! reach another machine.

mod common;
use common::World;
use std::path::Path;

/// Every `.rs` file under `src/`, without comment lines.
fn sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let code: String = std::fs::read_to_string(&path)
                    .unwrap()
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .map(|l| format!("{l}\n"))
                    .collect();
                // Unit tests at the end of a file are not shipped code.
                let code = code.split("#[cfg(test)]").next().unwrap().to_string();
                out.push((path.strip_prefix(env!("CARGO_MANIFEST_DIR")).unwrap().display().to_string(), code));
            }
        }
    }
    let mut out = Vec::new();
    walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
    assert!(out.len() > 20, "the sources were found");
    out.sort();
    out
}

/// Files whose shipped code contains `needle`, with the number of times.
fn uses(needle: &str) -> Vec<(String, usize)> {
    sources()
        .into_iter()
        .filter_map(|(f, code)| Some((f, code.matches(needle).count())).filter(|(_, n)| *n > 0))
        .collect()
}

#[test]
fn safety_7_3_no_command_writes_outside_the_root_and_the_state_folder() {
    let w = World::new();
    w.artifact("plans", "x", "<p>x</p>");
    let elsewhere = w.base.join("elsewhere/plans/x");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("meta.json"), "{\"title\": \"outside\"}").unwrap();
    std::fs::write(elsewhere.join("index.html"), "<p>outside</p>").unwrap();
    let src = w.base.join("src-tree");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.html"), "<p>a</p>").unwrap();
    std::os::unix::fs::symlink(elsewhere.join("index.html"), src.join("link.html")).unwrap();
    let before = w.outside();
    let e = elsewhere.to_str().unwrap();
    let attempts: Vec<Vec<&str>> = vec![
        vec!["new", "../x", "y", "--title", "T", "--force"],
        vec!["new", "..", "y", "--title", "T", "--force"],
        vec!["new", "/tmp/artifacts-test-abs", "y", "--title", "T", "--force"],
        vec!["new", &e[1..], "y", "--title", "T", "--force"],
        vec!["new", "plans/../../up", "y", "--title", "T", "--force"],
        vec!["new", "plans", "..", "--title", "T"],
        vec!["new", "plans", "../../../up", "--title", "T"],
        vec!["new", "plans", "/abs/slug", "--title", "T"],
        vec!["touch", e],
        vec!["touch", "../elsewhere/plans/x"],
        vec!["touch", "plans/x/../../../elsewhere/plans/x"],
        vec!["touch", e, "--title", "Changed", "--link", "a=https://a.example"],
        vec!["rm", e],
        vec!["rm", "../elsewhere/plans/x"],
        vec!["rm", ".."],
        vec!["rm", "/"],
        vec!["restore", "../elsewhere"],
        vec!["restore", "plans/../x"],
        vec!["url", e],
        vec!["check", e],
        vec!["add", "../x", "y", "src-tree/a.html", "--title", "T", "--force"],
        vec!["add", "plans", "y", "src-tree", "--title", "T"],
        vec!["add", "plans", "y", "src-tree/link.html", "--title", "T"],
        vec!["add", "plans", "x", e],
        vec!["ls"],
        vec!["doctor"],
        vec!["integration", "show", "instructions"],
        vec!["config", "show"],
    ];
    for args in &attempts {
        let r = w.run(args);
        assert!(!r.stderr.contains("panicked"), "{args:?}: {}", r.stderr);
        assert_eq!(w.outside(), before, "{args:?} changed something outside the store root");
    }
    // The two that are allowed to succeed did so inside the root: a slug is made from any text.
    assert!(w.root.join("plans/untitled/meta.json").is_file());
    assert!(w.root.join("plans/up/meta.json").is_file());
    assert!(w.root.join("plans/abs-slug/meta.json").is_file());
    assert!(w.root.join("plans/x/index.html").is_file(), "`add plans x <folder>` copied into the artifact");
    // Nothing appeared beside an artifact's own files and the trash.
    let top: Vec<String> =
        std::fs::read_dir(&w.root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(top, ["plans"], "{top:?}");
    let state: Vec<String> = {
        let mut v: Vec<String> =
            std::fs::read_dir(&w.state).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    };
    assert_eq!(state, ["locks", "log.jsonl"], "the state folder holds the log and the locks");
}

#[test]
fn safety_7_7_nothing_deletes_a_tree_and_unlinks_are_on_a_short_list() {
    // One recursive delete: the browser profile `check` and the thumbnails make under the
    // system temp folder, removed through the handle that made it.
    assert_eq!(uses("remove_dir_all"), [("src/check.rs".to_string(), 1)]);
    for forbidden in
        ["remove_dir(", "AT_REMOVEDIR", "rmdir", "Command::new(\"rm", "trash::", "set_len(", "truncate(true)"]
    {
        assert_eq!(uses(forbidden), [], "{forbidden} must not appear in shipped code");
    }
    // Single files the crate wrote itself: old screenshots, and temporary files of a write.
    assert_eq!(uses("remove_file"), [("src/check.rs".to_string(), 1)]);
    assert_eq!(uses(".unlink_file("), [("src/meta.rs".to_string(), 1), ("src/store.rs".to_string(), 1)]);
    assert_eq!(uses("libc::unlinkat"), [("src/paths.rs".to_string(), 1)]);
    assert_eq!(uses("libc::unlink("), []);
    // A rename is how `rm`, `restore` and every atomic write work; they all go through one call.
    assert_eq!(uses("libc::renameat"), [("src/paths.rs".to_string(), 1)]);
    let std_renames: Vec<String> = uses("fs::rename").into_iter().map(|(f, _)| f).collect();
    assert_eq!(std_renames, ["src/check.rs", "src/thumbs.rs"], "pictures in the state folder only");
}

#[test]
fn safety_7_4_one_bind_and_its_address_is_the_loopback_constant() {
    assert_eq!(uses("TcpListener::bind("), [("src/serve/mod.rs".to_string(), 1)]);
    assert_eq!(uses("Listener::bind"), [("src/serve/mod.rs".to_string(), 1)]);
    let (_, code) = sources().into_iter().find(|(f, _)| f == "src/serve/mod.rs").unwrap();
    assert!(code.contains("TcpListener::bind((Ipv4Addr::LOCALHOST, port))"));
    for forbidden in [
        "0.0.0.0",
        "UNSPECIFIED",
        "Ipv6Addr",
        "UdpSocket",
        "UnixListener",
        "SO_REUSEPORT",
        "libc::bind",
        "libc::socket",
        "libc::listen",
    ] {
        assert_eq!(uses(forbidden), [], "{forbidden}");
    }
    // A listener a caller brings goes through `admit` (loopback, plain origins), which unit
    // tests in src/serve/mod.rs cover with addresses that are not loopback.
    let from_listener = code.split("pub fn from_listener").nth(1).unwrap().split("\n    }\n").next().unwrap();
    assert!(from_listener.contains("admit(addr, &opts)?;"), "from_listener must call admit: {from_listener}");
    let bind = code.split("pub fn bind(").nth(1).unwrap().split("\n    }\n").next().unwrap();
    assert!(bind.contains("Server::from_listener(store, opts, listener)"), "bind goes through from_listener");
    // No setting reaches the address: the config has no such key (see also config_rules_and_exit_8).
    let (_, config) = sources().into_iter().find(|(f, _)| f == "src/config.rs").unwrap();
    for key in ["bind", "listen", "address", "interface"] {
        assert!(!config.contains(&format!("{key}:")), "config.rs has a field named {key}");
    }
}

#[test]
fn safety_7_8_local_only_one_outgoing_connection_to_loopback_and_no_network_crates() {
    // The one connection the crate opens: the probe of its own port (`GET /_/id`).
    assert_eq!(uses("connect_timeout("), [("src/probe.rs".to_string(), 1)]);
    for other in ["::connect(", ".connect(", "libc::connect", "UnixStream", "UdpSocket"] {
        assert_eq!(uses(other), [], "{other}");
    }
    let (_, probe) = sources().into_iter().find(|(f, _)| f == "src/probe.rs").unwrap();
    assert!(probe.contains("SocketAddr::from((Ipv4Addr::LOCALHOST, port))"));
    assert!(probe.contains("TcpStream::connect_timeout(&addr"));
    for forbidden in ["ToSocketAddrs", "lookup_host", "getaddrinfo", "https://api", "reqwest", "ureq", "hyper"] {
        assert_eq!(uses(forbidden), [], "{forbidden}");
    }
    // Programs: git, a browser, the configured caller command. Never herdr or herd by name.
    let programs: Vec<(String, usize)> = uses("Command::new(");
    assert_eq!(
        programs.iter().map(|(f, _)| f.as_str()).collect::<Vec<_>>(),
        ["src/caller.rs", "src/check.rs", "src/history.rs"]
    );
    for forbidden in
        ["herdr", "Command::new(\"herd", "Command::new(\"sh\"", "Command::new(\"open\"", "Command::new(\"curl\""]
    {
        assert_eq!(uses(forbidden), [], "{forbidden}");
    }
    // The dependency tree, from the lock file: no HTTP client or server, TLS, resolver, async
    // runtime or libgit2. The crate is a member of the herd workspace, whose one lock file also
    // lists the other members' dependencies (herdr-client brings tokio), so only the packages
    // reachable from `artifacts` count.
    let lock = std::fs::read_to_string(workspace_root().join("Cargo.lock")).unwrap();
    let names = dependency_closure(&lock, "artifacts");
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    assert!(names.contains(&"serde_json") && names.contains(&"png"), "the lock file was read");
    let banned = [
        "reqwest",
        "hyper",
        "ureq",
        "curl",
        "curl-sys",
        "isahc",
        "attohttpc",
        "surf",
        "h2",
        "http",
        "tiny_http",
        "axum",
        "warp",
        "actix-web",
        "rocket",
        "rustls",
        "native-tls",
        "openssl",
        "openssl-sys",
        "ring",
        "webpki",
        "tokio",
        "async-std",
        "smol",
        "mio",
        "socket2",
        "trust-dns-resolver",
        "hickory-resolver",
        "dns-lookup",
        "git2",
        "libgit2-sys",
        "gix",
        "ssh2",
        "tungstenite",
    ];
    for name in &names {
        assert!(!banned.contains(name), "{name} must not be in the dependency tree");
    }
    let manifest = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    let deps = manifest.split("[dependencies]").nth(1).unwrap().split("[dev-dependencies]").next().unwrap();
    let direct: Vec<&str> = deps.lines().filter_map(|l| l.split_once(" = ").map(|(n, _)| n.trim())).collect();
    assert_eq!(direct, ["libc", "png", "serde", "serde_json", "toml"]);
}

/// The herd workspace root: this crate lives in `<root>/crates/artifacts`.
fn workspace_root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The workspace's target directory: `CARGO_TARGET_DIR` when set, else `<root>/target`.
fn target_dir() -> std::path::PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) if !dir.is_empty() => {
            let dir = std::path::PathBuf::from(dir);
            if dir.is_absolute() {
                dir
            } else {
                workspace_root().join(dir)
            }
        }
        _ => workspace_root().join("target"),
    }
}

/// Every package name reachable from `root` through the `dependencies` lists of a Cargo.lock
/// (version suffixes ignored, so every version of a name counts; dev-dependencies are listed
/// there too).
fn dependency_closure(lock: &str, root: &str) -> Vec<String> {
    let mut deps: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for block in lock.split("[[package]]").skip(1) {
        let Some(name) = block.lines().find_map(|l| l.strip_prefix("name = \"")).map(|l| l.trim_end_matches('"'))
        else {
            continue;
        };
        let mut list = Vec::new();
        if let Some(rest) = block.split("dependencies = [").nth(1) {
            for item in rest.split(']').next().unwrap_or("").split(',') {
                let item = item.trim().trim_matches('"');
                if let Some(dep) = item.split(' ').next().filter(|d| !d.is_empty()) {
                    list.push(dep.to_string());
                }
            }
        }
        deps.entry(name.to_string()).or_default().extend(list);
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut todo = vec![root.to_string()];
    while let Some(name) = todo.pop() {
        if seen.insert(name.clone()) {
            todo.extend(deps.get(&name).cloned().unwrap_or_default());
        }
    }
    seen.into_iter().collect()
}

#[test]
fn nothing_personal_is_in_the_source() {
    let home = std::env::var("HOME").unwrap_or_default();
    for (file, code) in sources() {
        for needle in ["/Users/", "4849"] {
            assert!(!code.contains(needle), "{file} contains {needle}");
        }
        assert!(home.len() < 4 || !code.contains(&home), "{file} contains the home folder");
    }
}

/// A release binary built by plain `cargo build --release` holds the build machine's home
/// folder in panic locations of its dependencies (`~/.cargo/registry/src/…`); `strip` does not
/// remove them. `build-release.sh` remaps the home folder. When a release binary is there, this
/// test holds that it was built that way.
#[test]
fn the_release_binary_holds_no_home_folder() {
    let bin = target_dir().join("release/artifacts");
    let Ok(bytes) = std::fs::read(&bin) else {
        eprintln!("no release binary at {}; nothing to look at", bin.display());
        return;
    };
    let mut needles: Vec<String> = Vec::new();
    for var in ["HOME", "CARGO_HOME"] {
        if let Ok(v) = std::env::var(var) {
            if v.len() >= 4 {
                needles.push(v);
            }
        }
    }
    for needle in needles {
        let hits = bytes.windows(needle.len()).filter(|w| *w == needle.as_bytes()).count();
        assert_eq!(hits, 0, "{} holds {needle} {hits} times; build it with ./build-release.sh", bin.display());
    }
}

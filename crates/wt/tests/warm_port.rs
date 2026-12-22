//! `wt new --warm` (clone the parent's build folders) and `wt port` (a port per worktree),
//! with the real binary against temporary repositories.

mod common;

use common::World;
use std::os::unix::fs::symlink;
use std::path::Path;

/// A parent with tracked `package.json` files at the top and in `web/`, and the build folders
/// a parent has after a build: `target/` and two `node_modules/`, all ignored by git.
fn built_repo(w: &World, name: &str) -> std::path::PathBuf {
    let app = w.repo(name);
    std::fs::create_dir_all(app.join("web")).unwrap();
    std::fs::write(app.join(".gitignore"), "target/\nnode_modules/\n").unwrap();
    std::fs::write(app.join("package.json"), "{}\n").unwrap();
    std::fs::write(app.join("web/package.json"), "{}\n").unwrap();
    w.git(&app, &["add", "."]);
    w.git(&app, &["commit", "-q", "-m", "packages"]);
    std::fs::create_dir_all(app.join("node_modules/left-pad")).unwrap();
    std::fs::write(app.join("node_modules/left-pad/index.js"), "pad\n").unwrap();
    std::fs::create_dir_all(app.join("web/node_modules/ui")).unwrap();
    std::fs::write(app.join("web/node_modules/ui/index.js"), "ui\n").unwrap();
    app
}

fn warnings(v: &serde_json::Value) -> Vec<String> {
    v["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap().to_string())
        .collect()
}

/// True when this file system can't clone: the run said so and cloned nothing.
fn no_clonefile(v: &serde_json::Value) -> bool {
    warnings(v).iter().any(|c| c == "warm_unavailable")
}

#[test]
fn w1_warm_clones_target_and_node_modules_into_the_new_worktree() {
    let w = World::new();
    let app = built_repo(&w, "app");
    std::fs::create_dir_all(app.join("target/debug")).unwrap();
    std::fs::write(app.join("target/debug/app"), "binary\n").unwrap();
    let r = w.wt(&["new", "app", "feature/x", "--warm", "--json"]);
    r.ok();
    let v = r.json();
    let dest = w.worktrees.join("app/feature-x");
    assert_eq!(v["result"]["path"], dest.to_str().unwrap());
    let warm = &v["result"]["warm"];
    if no_clonefile(&v) {
        assert_eq!(warm["cloned"], serde_json::json!([]));
        assert!(!dest.join("target").exists());
        return;
    }
    assert_eq!(
        warm["cloned"],
        serde_json::json!(["node_modules", "target", "web/node_modules"]),
        "{v}"
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("target/debug/app")).unwrap(),
        "binary\n"
    );
    assert!(dest.join("node_modules/left-pad/index.js").is_file());
    assert!(dest.join("web/node_modules/ui/index.js").is_file());
    // A clone, not a link: changing it leaves the parent's file alone.
    assert!(!std::fs::symlink_metadata(dest.join("target"))
        .unwrap()
        .file_type()
        .is_symlink());
    std::fs::write(dest.join("target/debug/app"), "changed\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(app.join("target/debug/app")).unwrap(),
        "binary\n"
    );
    // The worktree stays clean: the clones are ignored like the parent's.
    assert_eq!(w.git(&dest, &["status", "--porcelain"]), "");

    // Again on the reused worktree: everything is there already, nothing is replaced.
    let again = w.wt(&["new", "app", "feature/x", "--warm", "--json"]);
    again.ok();
    let v = again.json();
    assert_eq!(v["result"]["created"], false);
    assert_eq!(v["result"]["warm"]["cloned"], serde_json::json!([]));
    let skipped = v["result"]["warm"]["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 3);
    assert!(skipped
        .iter()
        .all(|s| s["why"].as_str().unwrap().contains("already exists")));
    assert_eq!(
        std::fs::read_to_string(dest.join("target/debug/app")).unwrap(),
        "changed\n"
    );
}

#[test]
fn w2_a_target_that_is_a_link_is_never_followed_or_cloned() {
    let w = World::new();
    let app = built_repo(&w, "app");
    let elsewhere = w.root.join("elsewhere/shared-target");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("big"), "shared\n").unwrap();
    symlink(&elsewhere, app.join("target")).unwrap();
    let r = w.wt(&["new", "app", "feature/y", "--warm", "--json"]);
    r.ok();
    let v = r.json();
    let dest = w.worktrees.join("app/feature-y");
    assert!(warnings(&v).contains(&"warm_link".to_string()), "{v}");
    let skipped = v["result"]["warm"]["skipped"].as_array().unwrap();
    let target = skipped.iter().find(|s| s["path"] == "target").unwrap();
    assert!(target["why"].as_str().unwrap().contains("symbolic link"));
    assert!(std::fs::symlink_metadata(dest.join("target")).is_err());
    if !no_clonefile(&v) {
        assert_eq!(
            v["result"]["warm"]["cloned"],
            serde_json::json!(["node_modules", "web/node_modules"])
        );
    }
    // The plain form says why on stderr and prints only the path on stdout.
    let plain = w.wt(&["new", "app", "feature/z", "--warm"]);
    plain.ok();
    assert_eq!(
        plain.stdout,
        format!("{}\n", w.worktrees.join("app/feature-z").display())
    );
    assert!(
        plain.stderr.contains("target not cloned"),
        "{}",
        plain.stderr
    );
}

#[test]
fn w3_without_warm_nothing_is_cloned() {
    let w = World::new();
    let app = built_repo(&w, "app");
    std::fs::create_dir_all(app.join("target")).unwrap();
    let v = w.wt(&["new", "app", "feature/x", "--json"]).json();
    assert_eq!(v["result"]["warm"], serde_json::Value::Null);
    let dest = w.worktrees.join("app/feature-x");
    assert!(!dest.join("target").exists() && !dest.join("node_modules").exists());
}

fn port_of(v: &serde_json::Value) -> u64 {
    v["result"]["port"].as_u64().unwrap()
}

#[test]
fn p1_a_worktree_has_one_port_wherever_it_is_asked() {
    let w = World::new();
    w.repo("app");
    let r = w.wt(&["new", "app", "feature/ACME-123"]);
    r.ok();
    // FNV-1a of "app/feature-ACME-123", in 20000-29999.
    assert!(
        r.stderr.contains("wt: port 27659 (WT_PORT)"),
        "{}",
        r.stderr
    );
    let dest = r.path();
    let v = w.wt(&["new", "app", "feature/ACME-123", "--json"]).json();
    assert_eq!(port_of(&v), 27659);
    assert_eq!(
        w.wt(&["port", "app", "feature/ACME-123"]).ok().stdout,
        "27659\n"
    );
    assert_eq!(w.wt(&["port", "app", "feature-ACME-123"]).stdout, "27659\n");
    // From inside the worktree, with no arguments, even from a folder below its top.
    std::fs::create_dir_all(dest.join("sub")).unwrap();
    assert_eq!(w.wt_in(&dest.join("sub"), &["port"]).ok().stdout, "27659\n");
    assert_eq!(
        w.wt_in(&dest, &["port", "--export"]).stdout,
        "export WT_PORT=27659\n"
    );
    assert_eq!(w.wt(&["port", dest.to_str().unwrap()]).stdout, "27659\n");
    let v = w.wt_in(&dest, &["port", "--json"]).json();
    assert_eq!(v["result"]["env"], "WT_PORT");
    assert_eq!(v["result"]["branch"], "feature/ACME-123");
    assert_eq!(v["result"]["path"], dest.to_str().unwrap());
    assert_eq!(port_of(&v), 27659);
    // `path` and `ls` carry it too.
    let v = w.wt(&["path", "app", "feature/ACME-123", "--json"]).json();
    assert_eq!(port_of(&v), 27659);
    let v = w.wt(&["ls", "--json", "--offline"]).json();
    assert_eq!(v["result"]["rows"][0]["port"], 27659);
    // Another worktree gets another port.
    let other = w.wt(&["new", "app", "feature/other", "--json"]).json();
    assert_ne!(port_of(&other), 27659);
    assert!((20000..30000).contains(&port_of(&other)));
}

#[test]
fn p2_no_port_for_a_parent_or_a_worktree_that_is_not_there() {
    let w = World::new();
    let app = w.repo("app");
    let r = w.wt_in(&app, &["port", "--json"]);
    assert_eq!(r.code, 6, "{}", r.stderr);
    assert!(r.stderr.contains("parent checkout"), "{}", r.stderr);
    let r = w.wt_in(Path::new(&w.home), &["port"]);
    assert_eq!(r.code, 6, "{}", r.stderr);
    let r = w.wt(&["port", "app", "missing"]);
    assert_eq!(r.code, 6, "{}", r.stderr);
    assert_eq!(r.stderr, "wt: no worktree for missing\n");
    let r = w.wt(&["port", "a", "b", "c"]);
    assert_eq!(r.code, 2);
}

/// Two branch names of `repo` whose worktrees hash to the same port, the first sorting first.
fn colliding(repo: &str) -> (String, String) {
    let mut seen = std::collections::HashMap::new();
    for i in 0.. {
        let name = format!("c{i}");
        let p = wt::port::for_key(&format!("{repo}/{name}"));
        if let Some(first) = seen.insert(p, name.clone()) {
            return (first, name);
        }
    }
    unreachable!()
}

/// The port after `p`, wrapping round to the first.
fn after(p: u64) -> u64 {
    if p == 29999 {
        20000
    } else {
        p + 1
    }
}

fn port_note(r: &common::Run) -> bool {
    r.json()["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "port_moved")
}

#[test]
fn p3_a_worktree_whose_port_is_taken_gets_the_next_free_one_and_keeps_it() {
    let w = World::new();
    w.repo("app");
    let (a, b) = colliding("app");
    let h = wt::port::for_key(&format!("app/{a}")) as u64;
    let ra = w.wt(&["new", "app", &a, "--json"]);
    ra.ok();
    assert_eq!(port_of(&ra.json()), h);
    assert!(!port_note(&ra));
    // The second one hashes to the same port: it gets the next free one, and says so.
    let rb = w.wt(&["new", "app", &b, "--json"]);
    rb.ok();
    let pb = port_of(&rb.json());
    assert_eq!(pb, after(h), "{}", rb.stderr);
    assert_eq!(rb.json()["result"]["port_hashed"], h);
    assert!(port_note(&rb), "{}", rb.stderr);
    assert!(
        rb.stderr.contains(&format!("port {h} is taken by "))
            && rb.stderr.contains(&format!("it gets {pb}")),
        "{}",
        rb.stderr
    );
    let plain = w.wt(&["new", "app", &b]);
    assert!(
        plain.stderr.contains(&format!("wt: port {pb} (WT_PORT)")),
        "{}",
        plain.stderr
    );
    // Recorded: every command gives each the same port from now on, and says it only once.
    let again = w.wt(&["port", "app", &b, "--json"]);
    assert_eq!(port_of(&again.json()), pb);
    assert!(!port_note(&again));
    assert_eq!(w.wt(&["port", "app", &a]).stdout, format!("{h}\n"));
    assert_eq!(w.wt(&["port", "app", &b]).stdout, format!("{pb}\n"));
    let v = w.wt(&["path", "app", &b, "--json"]).json();
    assert_eq!(port_of(&v), pb);
    let rows = w.wt(&["ls", "--json", "--offline"]).json()["result"]["rows"].clone();
    let by_branch = |name: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|r| r["branch"] == name)
            .unwrap()["port"]
            .as_u64()
            .unwrap()
    };
    assert_eq!((by_branch(&a), by_branch(&b)), (h, pb));
    assert!(w.state.join("ports.json").is_file());
    // Once the first worktree is gone, the second keeps the port it was given.
    w.wt(&["rm", "app", &a]).ok();
    assert_eq!(w.wt(&["port", "app", &b]).stdout, format!("{pb}\n"));
}

#[test]
fn p4_worktrees_made_without_wt_are_told_apart_in_name_order() {
    let w = World::new();
    let app = w.repo("app");
    let (a, b) = colliding("app");
    let h = wt::port::for_key(&format!("app/{a}")) as u64;
    // Made by git, so wt has recorded no port for either; asked about the later one first.
    for name in [&b, &a] {
        let dest = w.worktrees.join("app").join(name);
        w.git(
            &app,
            &["worktree", "add", "-q", "-b", name, dest.to_str().unwrap()],
        );
    }
    let r = w.wt(&["port", "app", &b, "--json"]);
    assert_eq!(port_of(&r.json()), after(h), "{}", r.stderr);
    assert!(port_note(&r));
    assert_eq!(w.wt(&["port", "app", &a]).stdout, format!("{h}\n"));
}

/// `clean --json` (dry run and `--apply`) gives each row the port `ls` gives it, the moved one
/// included, not the hashed one.
#[test]
fn p5_clean_reports_the_recorded_port_after_a_collision() {
    let w = World::new();
    w.repo("app");
    let (a, b) = colliding("app");
    let h = wt::port::for_key(&format!("app/{a}")) as u64;
    w.wt(&["new", "app", &a]).ok();
    w.wt(&["new", "app", &b]).ok();
    for args in [
        vec!["clean", "--json", "--offline"],
        vec!["clean", "--apply", "--json", "--offline"],
    ] {
        let rows = w.wt(&args).json()["result"]["rows"].clone();
        let port = |name: &str| {
            rows.as_array()
                .unwrap()
                .iter()
                .find(|r| r["branch"] == name)
                .unwrap_or_else(|| panic!("{rows}"))["port"]
                .as_u64()
                .unwrap()
        };
        assert_eq!((port(&a), port(&b)), (h, after(h)), "{args:?}");
    }
}

/// A worktree made before `wt` recorded ports may run a dev server on its hashed port. The
/// first `wt new` that records them keeps it there and moves the newcomer, even when the
/// newcomer's name sorts first. PR #71 took them in name order, which moved the existing one.
#[test]
fn p6_a_new_worktree_never_moves_an_existing_one_off_its_hashed_port() {
    let w = World::new();
    let app = w.repo("app");
    let (first, later) = colliding("app");
    let h = wt::port::for_key(&format!("app/{first}")) as u64;
    let dest = w.worktrees.join("app").join(&later);
    w.git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &later,
            dest.to_str().unwrap(),
        ],
    );
    assert!(!w.state.join("ports.json").exists());
    let r = w.wt(&["new", "app", &first, "--json"]);
    r.ok();
    assert_eq!(port_of(&r.json()), after(h), "{}", r.stderr);
    assert!(port_note(&r));
    assert_eq!(w.wt(&["port", "app", &later]).stdout, format!("{h}\n"));
}

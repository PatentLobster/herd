//! The store commands through the binary: output keys, exit codes and `error.code`.

mod common;
use common::{Run, World};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn keys(v: &Value) -> Vec<&str> {
    v.as_object().unwrap().keys().map(String::as_str).collect()
}

fn script(w: &World, name: &str, body: &str) -> String {
    let path = w.base.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

/// The id of a process that has ended.
fn dead_pid() -> u32 {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

fn log_ops(w: &World) -> Vec<String> {
    std::fs::read_to_string(w.state.join("log.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["op"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a1_help_is_generated_and_names_no_path() {
    let w = World::new();
    let r = w.run(&["--help"]);
    r.ok();
    for word in
        ["serve", "new", "touch", "add", "url", "ls", "check", "rm", "restore", "doctor", "config", "integration"]
    {
        assert!(r.stdout.contains(&format!("artifacts {word}")), "{word}");
    }
    assert!(!r.stdout.contains("/Users") && !r.stdout.contains("/home/") && !r.stdout.contains("Repos"));
}

#[test]
fn a2_a5_usage_errors_exit_2() {
    let w = World::new();
    assert_eq!(w.run(&[]).code, 2);
    w.run(&["frobnicate", "--json"]).fails(2, "usage");
    w.run(&["ls", "--bogus", "--json"]).fails(2, "usage");
    w.run(&["ls", "-x", "--json"]).fails(2, "usage");
    w.run(&["new", "plans", "x", "--json"]).fails(2, "usage");
    w.run(&["new", "plans", "--title", "T", "--json"]).fails(2, "usage");
    w.run(&["touch", "--json"]).fails(2, "usage");
    w.run(&["touch", "plans/x", "--link", "nolabel", "--json"]).fails(2, "usage");
    w.run(&["touch", "plans/x", "--link", "x=javascript:alert(1)", "--json"]).fails(2, "usage");
    w.run(&["check", "plans/x", "--view", "tv", "--json"]).fails(2, "usage");
    w.run(&["config", "nonsense", "--json"]).fails(2, "usage");
    // Without --json a failure prints nothing on stdout and a message on stderr.
    let plain = w.run(&["frobnicate"]);
    assert_eq!((plain.code, plain.stdout.as_str()), (2, ""));
    assert!(plain.stderr.starts_with("artifacts: "));
}

#[test]
fn a3_version_and_the_envelope() {
    let w = World::new();
    let v = w.run(&["--version", "--json"]).ok().json();
    assert_eq!(v["result"], json!({"name": "artifacts", "version": env!("CARGO_PKG_VERSION"), "schema": 1}));
    assert!(w.run(&["--version"]).stdout.starts_with("artifacts 0."));
    let made = w.run(&["new", "plans", "x", "--title", "T", "--json"]).ok().json();
    assert_eq!(keys(&made), ["schema", "ok", "command", "result", "warnings"]);
    assert_eq!(
        (made["schema"].clone(), made["ok"].clone(), made["command"].clone()),
        (json!(1), json!(true), json!("new"))
    );
    assert_eq!(made["warnings"][0]["code"], "no_session");
    let failed = w.run(&["touch", "plans/nope", "--json"]);
    assert_eq!(keys(&failed.json()), ["schema", "ok", "command", "error"]);
    failed.fails(6, "not_found");
    assert_eq!(failed.stdout.lines().count(), 1, "exactly one document on stdout");
}

#[test]
fn a4_the_v1_variables_still_work() {
    let w = World::new();
    let other = w.base.join("other-store");
    let other_s = other.display().to_string();
    let env = [
        ("ARTIFACTS_ROOT", other_s.as_str()),
        ("ARTIFACTS_PORT", "5999"),
        ("ARTIFACTS_HARNESS", "pi"),
        ("ARTIFACTS_SESSION", "sess-1"),
    ];
    let out = w.run_env(&["new", "plans", "x", "--title", "T"], &env).ok().json();
    assert_eq!(out["dir"], json!(other.join("plans/x")));
    assert_eq!(out["url"], "http://localhost:5999/a/plans/x/");
    let meta: Value = serde_json::from_str(&std::fs::read_to_string(other.join("plans/x/meta.json")).unwrap()).unwrap();
    assert_eq!((meta["harness"].as_str(), meta["sessions"][0]["id"].as_str()), (Some("pi"), Some("sess-1")));
    let shown = w.run_env(&["config", "show", "--json"], &env).ok().json();
    assert_eq!(shown["result"]["sources"]["store.root"], "env ARTIFACTS_ROOT");
    assert_eq!(shown["result"]["sources"]["serve.port"], "env ARTIFACTS_PORT");
    assert_eq!(shown["result"]["sources"]["store.state"], "file");
    assert_eq!(shown["result"]["sources"]["serve.index"], "default");
}

#[test]
fn n1_n5_n7_n9_n10_new_makes_the_folder_and_meta_json() {
    let w = World::new();
    let r = w.run_env(
        &["new", "Reviews", "Widget Review!", "--title", "Widget review", "--description", "Findings"],
        &[("ARTIFACTS_HARNESS", "claude"), ("ARTIFACTS_SESSION", "0b5c1a2f-aaaa")],
    );
    r.ok();
    let dir = w.root.join("reviews/widget-review");
    // One line, v1's three keys in v1's order and the version, written the way Python wrote them.
    assert_eq!(
        r.stdout,
        format!(
            "{{\"dir\": \"{d}\", \"index\": \"{d}/index.html\", \"url\": \"http://localhost:{p}/a/reviews/widget-review/\", \"version\": 1}}\n",
            d = dir.display(),
            p = w.port
        )
    );
    assert!(dir.is_dir());
    assert!(!dir.join("index.html").exists(), "the agent writes index.html");
    let text = std::fs::read_to_string(dir.join("meta.json")).unwrap();
    assert!(text.starts_with(
        "{\n  \"title\": \"Widget review\",\n  \"description\": \"Findings\",\n  \"category\": \"reviews\",\n"
    ));
    assert!(text.ends_with("}\n") && !text.ends_with("}\n\n"), "one trailing newline");
    let meta: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        keys(&meta),
        [
            "title",
            "description",
            "category",
            "id",
            "created",
            "updated",
            "harness",
            "source",
            "claude_url",
            "links",
            "session",
            "sessions",
            "version",
            "versions"
        ]
    );
    assert_eq!(meta["source"], "local");
    assert_eq!(meta["claude_url"], Value::Null);
    assert_eq!(meta["harness"], "claude");
    let created = meta["created"].as_str().unwrap();
    assert_eq!(created.len(), 20, "YYYY-MM-DDTHH:MM:SSZ");
    assert!(created.ends_with('Z') && &created[10..11] == "T" && meta["updated"] == meta["created"]);
    let cwd = w.base.display().to_string();
    assert_eq!(
        meta["session"],
        json!({"id": "0b5c1a2f-aaaa", "cwd": cwd, "confidence": "published",
               "resume": format!("cd {cwd} && claude --resume 0b5c1a2f-aaaa")})
    );
    assert_eq!(
        meta["sessions"],
        json!([{"id": "0b5c1a2f-aaaa", "harness": "claude", "cwd": cwd, "first_seen": created, "evidence": ["created"]}])
    );
    assert_eq!(meta["version"], 1);
    assert_eq!(
        meta["versions"],
        json!([{"n": 1, "at": created, "op": "new", "harness": "claude", "session": "0b5c1a2f-aaaa"}])
    );
    let j = w.run(&["new", "plans", "second", "--title", "T", "--json"]).ok().json();
    assert_eq!(keys(&j["result"]), ["dir", "index", "url", "version", "path", "created"]);
    assert_eq!((j["result"]["path"].clone(), j["result"]["created"].clone()), (json!("plans/second"), json!(true)));
    assert_eq!(log_ops(&w), ["new", "new"]);
}

#[test]
fn n2_n3_categories_come_from_the_config_and_pass_the_name_rule() {
    let w = World::new();
    let r = w.run(&["new", "notes", "x", "--title", "T", "--json"]);
    r.fails(7, "category_not_allowed");
    assert!(r.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("plans, incidents, reviews, designs, boards, misc"));
    assert!(!w.root.join("notes").exists());
    w.run(&["new", "notes", "x", "--title", "T", "--force"]).ok();
    assert!(w.root.join("notes/x/meta.json").is_file());
    // v1 defect 2: with --force the category is still a name, never a path.
    for bad in ["../escape", "/abs", "..", ".", "a/b", ".hidden", "a b", "é"] {
        w.run(&["new", bad, "x", "--title", "T", "--force", "--json"]).fails(7, "name_not_allowed");
    }
    let other = World::build("", "categories = [\"notes\", \"logs\"]");
    other.run(&["new", "notes", "x", "--title", "T"]).ok();
    other.run(&["new", "plans", "x", "--title", "T", "--json"]).fails(7, "category_not_allowed");
    let open = World::build("", "other_categories = true");
    open.run(&["new", "anything-goes", "x", "--title", "T"]).ok();
}

#[test]
fn n4_the_slug_is_made_by_v1s_rule() {
    let w = World::new();
    let slug = |arg: &str| {
        w.run(&["new", "misc", arg, "--title", "T", "--json"]).ok().json()["result"]["path"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(slug("My Report (v2).html"), "misc/my-report-v2-html");
    assert_eq!(slug("../../etc/passwd"), "misc/etc-passwd");
    assert_eq!(slug("???"), "misc/untitled");
    assert_eq!(slug(&"x".repeat(90)), format!("misc/{}", "x".repeat(60)));
}

#[test]
fn n6_a_repeat_keeps_meta_json_and_replaces_title_and_description() {
    let w = World::new();
    w.run_env(&["new", "plans", "x", "--title", "One", "--description", "first"], &[("ARTIFACTS_SESSION", "s1")]).ok();
    let before = w.meta("plans/x");
    let again =
        w.run_env(&["new", "plans", "x", "--title", "Two", "--json"], &[("ARTIFACTS_SESSION", "s2")]).ok().json();
    assert_eq!(again["result"]["created"], false);
    let after = w.meta("plans/x");
    assert_eq!((after["title"].as_str(), after["description"].as_str()), (Some("Two"), Some("first")));
    assert_eq!(after["created"], before["created"]);
    assert_eq!(after["sessions"], before["sessions"], "no session is added on a repeat");
    // A meta.json that does not parse is an error with a message, and is never overwritten.
    let file = w.root.join("plans/x/meta.json");
    std::fs::write(&file, "{\"title\": \"cut").unwrap();
    let r = w.run(&["new", "plans", "x", "--title", "Three", "--json"]);
    r.fails(1, "io");
    assert!(!r.stderr.contains("panicked"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\"title\": \"cut");
}

#[test]
fn t1_dir_is_absolute_or_relative_to_the_working_directory_or_the_root() {
    let w = World::new();
    let dir = w.artifact("plans", "x", "<p>x</p>");
    let path = |r: &Run| r.ok().json()["result"]["path"].as_str().unwrap().to_string();
    assert_eq!(path(&w.run(&["touch", dir.to_str().unwrap(), "--json"])), "plans/x");
    assert_eq!(path(&w.run(&["touch", "plans/x", "--json"])), "plans/x");
    assert_eq!(path(&w.run(&["touch", "plans/x/", "--json"])), "plans/x");
    assert_eq!(path(&w.run_with(&["touch", ".", "--json"], &[], &dir)), "plans/x");
    assert_eq!(path(&w.run_with(&["touch", "x", "--json"], &[], &w.root.join("plans"))), "plans/x");
    assert_eq!(path(&w.run_with(&["url", "../x", "--json"], &[], &dir)), "plans/x");
}

#[test]
fn t2_t3_only_an_artifact_folder_under_the_root_is_accepted() {
    let w = World::new();
    let dir = w.artifact("plans", "x", "<p>x</p>");
    std::fs::create_dir_all(dir.join("deep")).unwrap();
    std::fs::write(dir.join("deep/meta.json"), "{}").unwrap();
    let elsewhere = w.base.join("elsewhere/plans/x");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("meta.json"), "{\"title\": \"outside\"}").unwrap();
    for cmd in ["touch", "url", "rm", "check"] {
        w.run(&[cmd, "plans/missing", "--json"]).fails(6, "not_found");
        w.run(&[cmd, elsewhere.to_str().unwrap(), "--json"]).fails(5, "outside_root");
        w.run(&[cmd, w.root.to_str().unwrap(), "--json"]).fails(5, "outside_root");
        w.run(&[cmd, "plans", "--json"]).fails(5, "outside_root");
        w.run(&[cmd, "plans/x/deep", "--json"]).fails(5, "outside_root"); // any depth was accepted in v1
        w.run(&[cmd, "../elsewhere/plans/x", "--json"]).fails(5, "outside_root");
        w.run(&[cmd, "/", "--json"]).fails(5, "outside_root");
    }
    assert_eq!(std::fs::read_to_string(elsewhere.join("meta.json")).unwrap(), "{\"title\": \"outside\"}");
    // A folder without meta.json is not an artifact for touch and url.
    std::fs::create_dir_all(w.root.join("plans/bare")).unwrap();
    w.run(&["touch", "plans/bare", "--json"]).fails(6, "not_found");
    w.run(&["url", "plans/bare", "--json"]).fails(6, "not_found");
}

#[test]
fn t4_t5_t6_t7_t10_touch_records_the_update_and_the_session() {
    let w = World::new();
    w.run(&["new", "plans", "x", "--title", "T"]).ok(); // made without a session
    let before = w.meta("plans/x");
    assert_eq!((before["session"].clone(), before["sessions"].clone()), (Value::Null, json!([])));
    std::fs::write(
        w.root.join("plans/x/meta.json"),
        serde_json::to_string_pretty(&{
            let mut m = before.clone();
            m["updated"] = json!("2020-01-01T00:00:00Z");
            m
        })
        .unwrap(),
    )
    .unwrap();
    let r = w.run_env(&["touch", "plans/x"], &[("ARTIFACTS_HARNESS", "codex"), ("ARTIFACTS_SESSION", "thread-9")]);
    r.ok();
    let out: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(keys(&out), ["dir", "url", "updated", "committed", "version"]);
    assert_eq!(out["version"], 2, "new recorded version 1");
    assert!(r.stdout.starts_with("{\"dir\": \""), "written the way Python wrote it");
    assert_eq!(out["committed"], false);
    let m = w.meta("plans/x");
    assert_ne!(m["updated"], "2020-01-01T00:00:00Z");
    assert_eq!(m["updated"], out["updated"]);
    assert_eq!(m["sessions"][0]["id"], "thread-9");
    assert_eq!(m["sessions"][0]["evidence"], json!(["updated"]));
    assert_eq!(m["session"]["id"], "thread-9");
    assert!(m["session"]["resume"].as_str().unwrap().ends_with("&& codex resume thread-9"));
    // The same session again adds no entry; another one is appended; `session` stays the first.
    w.run_env(&["touch", "plans/x"], &[("ARTIFACTS_SESSION", "thread-9")]).ok();
    w.run_env(&["touch", "plans/x"], &[("ARTIFACTS_SESSION", "other")]).ok();
    let m = w.meta("plans/x");
    assert_eq!(m["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(m["session"]["id"], "thread-9");
    w.run(&[
        "touch",
        "plans/x",
        "--claude-url",
        "https://claude.example/a/1",
        "--description",
        "New words",
        "--title",
        "New title",
        "--link",
        "docs=https://docs.example/x",
    ])
    .ok();
    let m = w.meta("plans/x");
    assert_eq!(m["claude_url"], "https://claude.example/a/1");
    assert_eq!(m["links"], json!({"docs": "https://docs.example/x", "claude.ai": "https://claude.example/a/1"}));
    assert_eq!((m["description"].as_str(), m["title"].as_str()), (Some("New words"), Some("New title")));
    let j = w.run(&["touch", "plans/x", "--json"]).ok().json();
    assert_eq!(keys(&j["result"]), ["dir", "url", "updated", "committed", "version", "path"]);
}

#[test]
fn t8_two_touches_at_once_lose_no_session() {
    let w = World::new();
    w.run(&["new", "plans", "x", "--title", "T"]).ok();
    let children: Vec<_> = (0..12)
        .map(|i| {
            w.cmd().args(["touch", "plans/x", "--session", &format!("sess-{i:02}"), "--harness", "claude"]).output()
        })
        .map(|r| r.unwrap())
        .collect::<Vec<_>>();
    assert!(children.iter().all(|o| o.status.success()));
    // In parallel this time.
    let handles: Vec<_> = (12..30)
        .map(|i| {
            let mut cmd = w.cmd();
            cmd.args(["touch", "plans/x", "--session", &format!("sess-{i:02}"), "--harness", "claude"]);
            cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
            cmd.spawn().unwrap()
        })
        .collect();
    for mut h in handles {
        assert!(h.wait().unwrap().success());
    }
    let m = w.meta("plans/x");
    let mut ids: Vec<&str> = m["sessions"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, (0..30).map(|i| format!("sess-{i:02}")).collect::<Vec<_>>());
    assert_eq!(std::fs::read_dir(w.root.join("plans/x")).unwrap().count(), 1, "no temporary file is left");
}

#[test]
fn u1_l1_l3_l4_url_and_ls() {
    let w = World::new();
    for (slug, updated, title, desc) in [
        ("old", "2026-01-05T08:00:00Z", "Old plan", "about widgets"),
        ("new", "2026-03-09T08:00:00Z", "New plan", ""),
        ("mid", "2026-02-01T08:00:00Z", "Middle", "nothing"),
    ] {
        let dir = w.root.join("plans").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("meta.json"),
            json!({"title": title, "description": desc, "updated": updated}).to_string(),
        )
        .unwrap();
    }
    // Sorted by `updated`, else `created`.
    let dir = w.root.join("reviews/created-only");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("meta.json"),
        json!({"title": "No update yet", "created": "2026-02-15T00:00:00Z"}).to_string(),
    )
    .unwrap();
    let r = w.run(&["ls"]);
    r.ok();
    let lines: Vec<&str> = r.stdout.lines().collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0], format!("2026-03-09  {:<55} New plan", "plans/new"));
    assert_eq!(
        lines[1],
        format!("  {:<55} No update yet", "reviews/created-only"),
        "no `updated`: an empty date, as in v1"
    );
    assert!(lines[2].starts_with("2026-02-01  plans/mid") && lines[3].starts_with("2026-01-05  plans/old"));
    // A case-insensitive substring of the line or of the description.
    assert_eq!(w.run(&["ls", "OLD"]).stdout.lines().count(), 1);
    assert_eq!(w.run(&["ls", "WIDGETS"]).stdout.lines().count(), 1);
    assert_eq!(w.run(&["ls", "2026-0"]).stdout.lines().count(), 3);
    assert_eq!(w.run(&["ls", "zzz"]).stdout, "");
    assert_eq!(w.run(&["ls", "--category", "reviews"]).stdout.lines().count(), 1);
    let r = w.run(&["url", "plans/old"]);
    assert_eq!(r.ok().stdout, format!("http://localhost:{}/a/plans/old/\n", w.port));
    let j = w.run(&["ls", "--json"]).ok().json();
    let row = &j["result"]["rows"][0];
    assert_eq!(
        keys(row),
        [
            "path",
            "category",
            "slug",
            "title",
            "description",
            "created",
            "updated",
            "harness",
            "has_index",
            "url",
            "dir",
            "links",
            "sessions",
            "version",
            "author"
        ]
    );
    assert_eq!(row["path"], "plans/new");
    assert_eq!(j["result"]["skipped"], json!([]));
    // An empty or missing store lists nothing and is no error.
    let empty = World::new();
    assert_eq!(empty.run(&["ls"]).ok().stdout, "");
}

#[test]
fn l2_l5_an_unreadable_meta_json_is_skipped_reported_and_never_overwritten() {
    let w = World::with_config("[limits]\nmeta_bytes = 2000\n");
    w.artifact("plans", "good", "<p>x</p>");
    let cut = w.root.join("plans/cut");
    std::fs::create_dir_all(&cut).unwrap();
    std::fs::write(cut.join("meta.json"), "{\"title\": \"half a fi").unwrap();
    let list = w.root.join("plans/a-list");
    std::fs::create_dir_all(&list).unwrap();
    std::fs::write(list.join("meta.json"), "[1, 2]").unwrap();
    let big = w.root.join("plans/too-big");
    std::fs::create_dir_all(&big).unwrap();
    std::fs::write(big.join("meta.json"), format!("{{\"title\": \"{}\"}}", "x".repeat(3000))).unwrap();
    std::fs::create_dir_all(w.root.join("plans/no-meta")).unwrap();
    std::fs::write(w.root.join("plans/no-meta/index.html"), "<p>served, not listed</p>").unwrap();

    let r = w.run(&["ls"]);
    r.ok();
    assert_eq!(r.stdout.lines().count(), 1);
    for name in ["plans/cut", "plans/a-list", "plans/too-big"] {
        assert!(r.stderr.contains(name), "{name} is named on stderr: {}", r.stderr);
    }
    assert!(!r.stderr.contains("no-meta"));
    let j = w.run(&["ls", "--json"]).ok().json();
    assert_eq!(j["result"]["skipped"], json!(["plans/a-list", "plans/cut", "plans/too-big"]));
    assert_eq!(j["warnings"].as_array().unwrap().len(), 3);
    assert_eq!(j["warnings"][0]["code"], "meta_skipped");
    // touch refuses, and the file keeps its bytes.
    w.run(&["touch", "plans/cut", "--json"]).fails(1, "io");
    assert_eq!(std::fs::read_to_string(cut.join("meta.json")).unwrap(), "{\"title\": \"half a fi");
    let doctor = w.run(&["doctor", "--json"]).ok().json();
    let find =
        |id: &str| doctor["result"]["checks"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();
    assert_eq!(find("meta")["ok"], false);
    assert!(find("meta")["note"].as_str().unwrap().contains("plans/cut"));
    assert!(find("no_meta")["note"].as_str().unwrap().contains("plans/no-meta"));
}

#[test]
fn m9_m12_unknown_keys_survive_a_rewrite_and_the_folder_wins() {
    let w = World::new();
    let dir = w.root.join("reviews/imported");
    std::fs::create_dir_all(&dir).unwrap();
    let v1 = "{\n  \"imported\": true,\n  \"title\": \"Größe\",\n  \"zz\": {\n    \"keep\": [\n      1,\n      2\n    ]\n  },\n  \"category\": \"somewhere-else\",\n  \"source\": \"claude\",\n  \"updated\": \"2026-01-01T00:00:00Z\",\n  \"sessions\": []\n}\n";
    std::fs::write(dir.join("meta.json"), v1).unwrap();
    w.run(&["touch", "reviews/imported"]).ok();
    let text = std::fs::read_to_string(dir.join("meta.json")).unwrap();
    let m: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        keys(&m),
        ["imported", "title", "zz", "category", "source", "updated", "sessions", "version", "versions"],
        "order kept; only the version is added"
    );
    assert!(text.contains("\"title\": \"Größe\""), "non-ASCII is kept as it is");
    assert!(text.starts_with("{\n  \"imported\": true,\n  \"title\": \"Größe\",\n  \"zz\": {\n    \"keep\": [\n      1,\n      2\n    ]\n  },\n"));
    assert_eq!(m["source"], "claude");
    let j = w.run(&["ls", "--json"]).ok().json();
    assert_eq!(j["result"]["rows"][0]["category"], "reviews", "the folder wins");
    assert_eq!(j["result"]["rows"][0]["path"], "reviews/imported");
}

#[test]
fn d2_d3_d4_who_is_publishing_each_source_and_their_order() {
    let mut w = World::new();
    let session = |r: &Run, w: &World, path: &str| {
        r.ok();
        w.meta(path)["sessions"][0].clone()
    };
    // Nothing known: recorded without a session, with a warning.
    let r = w.run(&["new", "plans", "none", "--title", "T", "--json"]);
    assert_eq!(r.ok().json()["warnings"][0]["code"], "no_session");
    assert_eq!(w.meta("plans/none")["sessions"], json!([]));
    // 3: a harness's own variable names the harness and the id.
    let r = w.run_env(&["new", "plans", "claude", "--title", "T"], &[("CLAUDE_CODE_SESSION_ID", "cc-1")]);
    let s = session(&r, &w, "plans/claude");
    assert_eq!((s["harness"].as_str(), s["id"].as_str()), (Some("claude"), Some("cc-1")));
    let r = w.run_env(&["new", "plans", "codex", "--title", "T"], &[("CODEX_THREAD_ID", "cx-1")]);
    assert_eq!(session(&r, &w, "plans/codex")["harness"], "codex");
    // 2 beats 3; 1 beats 2.
    let env = [("CLAUDE_CODE_SESSION_ID", "cc-1"), ("ARTIFACTS_SESSION", "env-1"), ("ARTIFACTS_HARNESS", "pi")];
    let r = w.run_env(&["new", "plans", "env", "--title", "T"], &env);
    let s = session(&r, &w, "plans/env");
    assert_eq!((s["harness"].as_str(), s["id"].as_str()), (Some("pi"), Some("env-1")));
    let r = w.run_env(&["new", "plans", "flag", "--title", "T", "--session", "flag-1", "--harness", "codex"], &env);
    let s = session(&r, &w, "plans/flag");
    assert_eq!((s["harness"].as_str(), s["id"].as_str()), (Some("codex"), Some("flag-1")));
    // 5: herd's session id and the pane are evidence beside the harness id.
    let env = [("ARTIFACTS_SESSION", "env-1"), ("HERD_SESSION", "s_01JF2Q8Z"), ("HERDR_PANE_ID", "w1:p3")];
    let r = w.run_env(&["new", "plans", "herd", "--title", "T"], &env);
    let s = session(&r, &w, "plans/herd");
    assert_eq!(keys(&s), ["id", "herd", "pane", "cwd", "first_seen", "evidence"]);
    assert_eq!((s["herd"].as_str(), s["pane"].as_str()), (Some("s_01JF2Q8Z"), Some("w1:p3")));
    // herd's id alone is enough to find the artifact again.
    let r = w.run_env(&["new", "plans", "herd-only", "--title", "T", "--json"], &[("HERD_SESSION", "s_02")]);
    assert_eq!(r.ok().json()["warnings"], json!([]));
    assert_eq!(w.meta("plans/herd-only")["session"], Value::Null);
    let found = w.run(&["ls", "--session", "s_02", "--json"]).ok().json();
    assert_eq!(found["result"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(w.run(&["ls", "--session", "env-1"]).stdout.lines().count(), 2);
    // A control character or an over-long value is not taken.
    w.set_env("ARTIFACTS_SESSION", "bad\u{7}id");
    w.run(&["new", "plans", "ctrl", "--title", "T"]).ok();
    assert_eq!(w.meta("plans/ctrl")["sessions"], json!([]));
}

#[test]
fn d1_the_caller_command_is_optional_bounded_and_blocks_nothing() {
    // 4: a configured command that prints the caller as JSON, read through session.keys.
    let mut w = World::new();
    let ok = script(
        &w,
        "whoami.sh",
        "echo '{\"session\": {\"harness\": \"pi\", \"harness_session\": \"pi-77\", \"id\": \"s_herd\"}}'",
    );
    let keys_line = "keys = { harness = \"session.harness\", id = \"session.harness_session\", herd = \"session.id\" }";
    std::fs::write(
        &w.config_file,
        format!("{}\n[session]\ncommand = [{ok:?}]\n{keys_line}\n", std::fs::read_to_string(&w.config_file).unwrap()),
    )
    .unwrap();
    w.run(&["new", "plans", "cmd", "--title", "T"]).ok();
    let s = w.meta("plans/cmd")["sessions"][0].clone();
    assert_eq!(
        (s["harness"].as_str(), s["id"].as_str(), s["herd"].as_str()),
        (Some("pi"), Some("pi-77"), Some("s_herd"))
    );
    // Variables come first: the command is not even asked when the id and harness are known.
    let marker = w.base.join("asked");
    let noisy = script(&w, "noisy.sh", &format!("touch {}\necho '{{}}'", marker.display()));
    let base_cfg = |w: &World, cmd: &str| {
        let head = std::fs::read_to_string(&w.config_file).unwrap();
        let head = head.split("[session]").next().unwrap().to_string();
        std::fs::write(&w.config_file, format!("{head}\n[session]\ncommand = [{cmd:?}]\n")).unwrap();
    };
    base_cfg(&w, &noisy);
    w.run_env(&["new", "plans", "known", "--title", "T"], &[("ARTIFACTS_SESSION", "x"), ("ARTIFACTS_HARNESS", "pi")])
        .ok();
    assert!(!marker.exists());
    w.run(&["new", "plans", "unknown", "--title", "T"]).ok();
    assert!(marker.exists());
    // A command that fails, prints rubbish, is missing or hangs: a warning, and the publish is done.
    for (name, body) in [("fail.sh", "exit 3"), ("rubbish.sh", "echo not json"), ("hang.sh", "sleep 30")] {
        let path = script(&w, name, body);
        base_cfg(&w, &path);
        let start = std::time::Instant::now();
        let r = w.run(&["touch", "plans/cmd", "--json"]);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(8),
            "{name} held the command for {:?}",
            start.elapsed()
        );
        let j = r.ok().json();
        let codes: Vec<&str> = j["warnings"].as_array().unwrap().iter().map(|x| x["code"].as_str().unwrap()).collect();
        assert!(codes.contains(&"session_command"), "{name}: {codes:?}");
    }
    base_cfg(&w, "/nonexistent/whoami");
    assert_eq!(w.run(&["touch", "plans/cmd", "--json"]).ok().json()["warnings"][0]["code"], "session_command");
    w.set_env("X", "y");
}

#[test]
fn m5_the_resume_command_comes_from_the_harness_table() {
    let w = World::with_config("[harness.pi]\nresume = \"cd {cwd} && pi --continue {id}\"\n[harness.mytool]\nsession_env = [\"MYTOOL_SESSION\"]\nresume = \"mytool attach {id}\"\n");
    let odd = w.base.join("my work");
    std::fs::create_dir_all(&odd).unwrap();
    w.run_with(&["new", "plans", "pi", "--title", "T", "--session", "p 1", "--harness", "pi"], &[], &odd).ok();
    assert_eq!(w.meta("plans/pi")["session"]["resume"], format!("cd '{}' && pi --continue 'p 1'", odd.display()));
    w.run_env(&["new", "plans", "mine", "--title", "T"], &[("MYTOOL_SESSION", "m-1")]).ok();
    let m = w.meta("plans/mine");
    assert_eq!((m["harness"].as_str(), m["session"]["resume"].as_str()), (Some("mytool"), Some("mytool attach m-1")));
    // A harness without a template: null, as v1 wrote for a harness it did not know.
    w.run(&["new", "plans", "other", "--title", "T", "--session", "o-1", "--harness", "somethingelse"]).ok();
    assert_eq!(w.meta("plans/other")["session"]["resume"], Value::Null);
}

#[test]
fn v1_v4_if_match_refuses_a_change_recorded_after_the_caller_read_the_artifact() {
    let w = World::new();
    let a = [("ARTIFACTS_HARNESS", "claude"), ("ARTIFACTS_SESSION", "aaaa1111-session")];
    let b = [("ARTIFACTS_HARNESS", "codex"), ("ARTIFACTS_SESSION", "bbbb2222-thread")];
    assert_eq!(w.run_env(&["new", "plans", "x", "--title", "T"], &a).ok().json()["version"], 1);
    // Both sessions read version 1; the first to record wins, the second is told.
    assert_eq!(w.run_env(&["touch", "plans/x", "--if-match", "1"], &a).ok().json()["version"], 2);
    let before = std::fs::read(w.root.join("plans/x/meta.json")).unwrap();
    let r = w.run_env(&["touch", "plans/x", "--if-match", "1", "--title", "B's title", "--json"], &b);
    r.fails(7, "stale");
    let message = r.json()["error"]["message"].as_str().unwrap().to_string();
    assert!(message.starts_with("plans/x is at version 2 (by claude aaaa1111 at "), "{message}");
    assert!(message.ends_with(", not 1: it changed after you read it"), "{message}");
    assert_eq!(std::fs::read(w.root.join("plans/x/meta.json")).unwrap(), before, "nothing was recorded");
    // `v2` and `2` are the same token; a word is a usage error.
    let j = w.run_env(&["touch", "plans/x", "--if-match", "v2", "--json"], &b).ok().json();
    assert_eq!(j["result"]["version"], 3);
    w.run(&["touch", "plans/x", "--if-match", "latest", "--json"]).fails(2, "usage");
    // `add --if-match` refuses before a byte is copied.
    let src = w.base.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("page.html"), "<p>new</p>").unwrap();
    let page = src.join("page.html");
    let page = page.to_str().unwrap();
    w.run_env(&["add", "plans", "x", page, "--if-match", "2", "--json"], &a).fails(7, "stale");
    assert!(!w.root.join("plans/x/index.html").exists(), "nothing was copied");
    let j = w.run_env(&["add", "plans", "x", page, "--if-match", "3", "--json"], &a).ok().json();
    assert_eq!(j["result"]["version"], 4);
    assert!(w.root.join("plans/x/index.html").exists());
    // An artifact that is not there has no version to match.
    w.run(&["add", "plans", "nothing-here", page, "--title", "T", "--if-match", "0", "--json"]).fails(6, "not_found");
    assert!(!w.root.join("plans/nothing-here").exists());
    // `ls` shows the version and who made it.
    let line = w.run(&["ls"]).ok().stdout.clone();
    assert!(line.trim_end().ends_with("T  [v4 by claude aaaa1111]"), "{line}");
    let row = w.run(&["ls", "--json"]).ok().json()["result"]["rows"][0].clone();
    assert_eq!(row["version"], 4);
    assert_eq!(
        (row["author"]["n"].clone(), row["author"]["op"].clone(), row["author"]["session"].clone()),
        (json!(4), json!("add"), json!("aaaa1111-session"))
    );
    assert_eq!(w.meta("plans/x")["versions"].as_array().unwrap().len(), 4);
    assert_eq!(w.meta("plans/x")["versions"][2]["harness"], "codex");
    assert_eq!(w.run(&["ls", "codex"]).stdout, "", "the author of an older version is not on the line");
}

#[test]
fn add_copies_files_in_and_records_the_update() {
    let w = World::new();
    let src = w.base.join("work");
    std::fs::create_dir_all(src.join("site/img")).unwrap();
    std::fs::write(src.join("report.html"), "<h1>report</h1>").unwrap();
    std::fs::write(src.join("data.json"), "{\"n\": 1}").unwrap();
    std::fs::write(src.join("site/img/a.png"), b"\x89PNG fake").unwrap();
    std::fs::write(src.join("site/style.css"), "body{}").unwrap();
    std::fs::write(src.join("site/.secret"), "token").unwrap();
    std::fs::create_dir_all(src.join("site/.git")).unwrap();
    std::fs::write(src.join("site/.git/config"), "[core]").unwrap();
    std::fs::write(src.join("site/meta.json"), "{\"title\": \"planted\"}").unwrap();

    let r = w.run_with(
        &[
            "add",
            "reviews",
            "Widget Review",
            "report.html",
            "data.json",
            "site",
            "--title",
            "Widget review",
            "--session",
            "s-9",
            "--json",
        ],
        &[],
        &src,
    );
    let j = r.ok().json();
    assert_eq!(
        keys(&j["result"]),
        ["dir", "url", "updated", "committed", "copied", "version", "path", "bytes", "created"]
    );
    assert_eq!(j["result"]["version"], 1, "an add that makes the artifact records one version");
    assert_eq!(j["result"]["path"], "reviews/widget-review");
    assert_eq!(j["result"]["created"], true);
    assert_eq!(j["result"]["copied"], json!(["index.html", "data.json", "img/a.png", "style.css"]));
    assert_eq!(j["result"]["bytes"], 15 + 8 + 9 + 6);
    assert!(j["warnings"].as_array().unwrap().iter().any(|x| x["code"] == "meta_skipped"));
    let dir = w.root.join("reviews/widget-review");
    assert_eq!(std::fs::read_to_string(dir.join("index.html")).unwrap(), "<h1>report</h1>");
    assert_eq!(std::fs::read(dir.join("img/a.png")).unwrap(), b"\x89PNG fake");
    assert!(!dir.join(".secret").exists() && !dir.join(".git").exists(), "dot files are skipped");
    let m = w.meta("reviews/widget-review");
    assert_eq!((m["title"].as_str(), m["sessions"][0]["id"].as_str()), (Some("Widget review"), Some("s-9")));
    assert_eq!(m["sessions"][0]["evidence"], json!(["created", "updated"]));
    assert_eq!(
        std::fs::read_to_string(src.join("report.html")).unwrap(),
        "<h1>report</h1>",
        "the source is left alone"
    );

    // Again: same names are replaced, nothing is removed, no title needed.
    std::fs::write(src.join("data.json"), "{\"n\": 2}").unwrap();
    let again = w.run_with(&["add", "reviews", "widget-review", "data.json", "--json"], &[], &src).ok().json();
    assert_eq!(again["result"]["created"], false);
    assert_eq!(std::fs::read_to_string(dir.join("data.json")).unwrap(), "{\"n\": 2}");
    assert!(dir.join("style.css").is_file() && dir.join("index.html").is_file());
    let names: Vec<_> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
    assert_eq!(log_ops(&w), ["new", "add", "add"]);

    w.run_with(&["add", "reviews", "fresh", "data.json", "--json"], &[], &src).fails(2, "usage"); // no --title
    w.run_with(&["add", "reviews", "fresh", "nope.html", "--title", "T", "--json"], &[], &src).fails(6, "not_found");
    w.run_with(&["add", "nonsense", "fresh", "data.json", "--title", "T", "--json"], &[], &src)
        .fails(7, "category_not_allowed");
    assert!(!w.root.join("reviews/fresh").exists());
}

#[test]
fn add_refuses_links_special_files_and_anything_past_a_limit_before_the_first_byte() {
    let w = World::with_config("[limits]\nadd_file_bytes = 100\nadd_total_bytes = 250\nadd_files = 4\n");
    let src = w.base.join("work");
    std::fs::create_dir_all(src.join("tree/sub")).unwrap();
    let canary = w.base.join("canary.txt");
    std::fs::write(&canary, "CANARY").unwrap();
    std::fs::write(src.join("ok.html"), "<p>ok</p>").unwrap();
    std::fs::write(src.join("tree/a.txt"), "a").unwrap();
    std::os::unix::fs::symlink(&canary, src.join("link.txt")).unwrap();
    std::os::unix::fs::symlink(&canary, src.join("tree/sub/inner-link.txt")).unwrap();
    std::os::unix::fs::symlink(src.join("tree"), src.join("tree-link")).unwrap();
    let add = |what: &[&str]| {
        let mut args = vec!["add", "misc", "x"];
        args.extend_from_slice(what);
        args.extend_from_slice(&["--title", "T", "--json"]);
        w.run_with(&args, &[], &src)
    };
    add(&["link.txt"]).fails(3, "symlink");
    add(&["ok.html", "tree"]).fails(3, "symlink"); // a link deep inside a folder source
    add(&["tree-link"]).fails(3, "symlink");
    // With a trailing slash (what shell completion adds) or `/.`, the link is still the source.
    add(&["tree-link/"]).fails(3, "symlink");
    add(&["tree-link//"]).fails(3, "symlink");
    add(&["tree-link/."]).fails(3, "symlink");
    add(&["link.txt/"]).fails(3, "symlink");
    let fifo = src.join("pipe");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    add(&["pipe"]).fails(3, "not_regular");
    std::fs::remove_file(src.join("tree/sub/inner-link.txt")).unwrap();
    // Limits: one file, all files, the count.
    std::fs::write(src.join("big.bin"), vec![0u8; 101]).unwrap();
    add(&["ok.html", "big.bin"]).fails(3, "too_large");
    for i in 0..3 {
        std::fs::write(src.join(format!("part{i}.bin")), vec![0u8; 90]).unwrap();
    }
    add(&["part0.bin", "part1.bin", "part2.bin"]).fails(3, "too_large");
    for i in 0..5 {
        std::fs::write(src.join(format!("tree/n{i}.txt")), "x").unwrap();
    }
    add(&["tree"]).fails(3, "too_large");
    assert!(!w.root.exists(), "nothing was created, because every refusal came before the first byte");
    add(&["ok.html", "part0.bin"]).ok();
    assert!(w.root.join("misc/x/index.html").is_file());
}

#[test]
fn m13_rm_moves_to_the_trash_and_restore_brings_it_back() {
    let w = World::new();
    let dir = w.artifact("plans", "x", "<p>keep me</p>");
    std::fs::create_dir_all(dir.join("img")).unwrap();
    std::fs::write(dir.join("img/a.bin"), [0u8, 1, 2, 255]).unwrap();
    let meta_before = std::fs::read(dir.join("meta.json")).unwrap();
    let r = w.run(&["rm", "plans/x", "--reason", "superseded", "--json"]).ok().json();
    assert_eq!(keys(&r["result"]), ["path", "trash", "committed"]);
    let trash = r["result"]["trash"].as_str().unwrap();
    assert!(trash.starts_with(".trash/20") && trash.ends_with("Z-plans__x"), "{trash}");
    assert!(!dir.exists());
    // Byte for byte in the trash.
    let t = w.root.join(trash);
    assert_eq!(std::fs::read(t.join("meta.json")).unwrap(), meta_before);
    assert_eq!(std::fs::read(t.join("index.html")).unwrap(), b"<p>keep me</p>");
    assert_eq!(std::fs::read(t.join("img/a.bin")).unwrap(), [0u8, 1, 2, 255]);
    assert_eq!(w.run(&["ls"]).stdout, "", "absent from every listing; the trash is not a category");
    w.run(&["rm", "plans/x", "--json"]).fails(6, "not_found");
    let log = std::fs::read_to_string(w.state.join("log.jsonl")).unwrap();
    let last: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(
        (last["op"].as_str(), last["reason"].as_str(), last["trash"].as_str()),
        (Some("rm"), Some("superseded"), Some(trash))
    );

    let back = w.run(&["restore", "plans/x", "--json"]).ok().json();
    assert_eq!(back["result"]["trash"], trash);
    assert_eq!(std::fs::read(dir.join("meta.json")).unwrap(), meta_before);
    assert_eq!(std::fs::read(dir.join("img/a.bin")).unwrap(), [0u8, 1, 2, 255]);
    assert!(!t.exists());
    assert_eq!(w.run(&["ls"]).stdout.lines().count(), 1);
    w.run(&["restore", "plans/x", "--json"]).fails(6, "not_found");
    w.run(&["restore", "plans", "--json"]).fails(5, "outside_root");
    // The place is taken: exit 7, and both copies stay.
    w.run(&["rm", "plans/x"]).ok();
    w.artifact("plans", "x", "<p>a newer one</p>");
    w.run(&["restore", "plans/x", "--json"]).fails(7, "conflict");
    assert_eq!(std::fs::read(dir.join("index.html")).unwrap(), b"<p>a newer one</p>");
    assert_eq!(std::fs::read_dir(w.root.join(".trash")).unwrap().count(), 1);
    // Two rm of the same name keep two copies; restore takes the newest.
    w.run(&["rm", "plans/x"]).ok();
    assert_eq!(std::fs::read_dir(w.root.join(".trash")).unwrap().count(), 2);
    w.run(&["restore", "plans/x"]).ok();
    assert_eq!(std::fs::read(dir.join("index.html")).unwrap(), b"<p>a newer one</p>");
    assert_eq!(log_ops(&w), ["new", "rm", "restore", "rm", "new", "rm", "restore"]);
}

#[test]
fn config_rules_and_exit_8() {
    let w = World::new();
    let rewrite = |text: &str| std::fs::write(&w.config_file, text).unwrap();
    let ok_store = format!("[store]\nroot = {:?}\nstate = {:?}\n", w.root, w.state);
    let must_fail = |text: String, needle: &str| {
        rewrite(&text);
        let r = w.run(&["config", "check", "--json"]);
        r.fails(8, "config");
        assert!(r.stderr.contains(needle), "{needle:?} not in {:?}", r.stderr);
    };
    must_fail(format!("{ok_store}\n[serve]\nprot = 1\n"), "prot"); // an unknown key is an error
    must_fail(format!("{ok_store}bind = \"0.0.0.0\"\n"), "bind"); // there is no key for the bind address
    must_fail(format!("{ok_store}\n[serve]\nbind = \"0.0.0.0\"\n"), "bind");
    must_fail(format!("{ok_store}\n[serve]\nhost = \"0.0.0.0\"\n"), "host");
    must_fail(format!("[store]\nroot = \"relative/path\"\nstate = {:?}\n", w.state), "absolute");
    must_fail(format!("[store]\nroot = {:?}\nstate = {:?}\n", w.home, w.state), "home folder");
    must_fail(format!("[store]\nroot = \"~\"\nstate = {:?}\n", w.state), "home folder");
    must_fail(format!("[store]\nroot = {:?}\nstate = {:?}\n", w.root, w.root.join("state")), "inside each other");
    must_fail(format!("[store]\nroot = {:?}\nstate = {:?}\n", w.state.join("store"), w.state), "inside each other");
    must_fail(format!("{ok_store}\n[pages]\nscripts = [\"https://*.example\"]\n"), "plain origin");
    must_fail(format!("{ok_store}\n[pages]\nstyles = [\"https://a.example; script-src *\"]\n"), "plain origin");
    must_fail(format!("{ok_store}\n[serve]\nframe_ancestors = [\"https://a.example/path\"]\n"), "plain origin");
    must_fail(format!("{ok_store}\n[serve]\nurl_host = \"0.0.0.0\"\n"), "url_host");
    must_fail(format!("{ok_store}\n[pages]\nisolation = \"host\"\n"), "not built yet");
    must_fail(format!("{ok_store}\n[history]\nmode = \"always\"\n"), "history.mode");
    must_fail(format!("{ok_store}categories = [\"../up\"]\n"), "categories");
    must_fail("this is not toml".to_string(), "config.toml");
    // A file named by ARTIFACTS_CONFIG must exist; a missing one in the default place is fine.
    let missing = w.base.join("nope.toml");
    w.run_env(&["ls", "--json"], &[("ARTIFACTS_CONFIG", missing.to_str().unwrap())]).fails(8, "config");
    // With ARTIFACTS_SANDBOX set, everything must be under it.
    rewrite(&ok_store);
    w.run(&["config", "check"]).ok();
    w.run_env(&["ls", "--json"], &[("ARTIFACTS_ROOT", "/tmp/artifacts-test-outside-sandbox")]).fails(8, "config");
    w.run_env(&["ls", "--json"], &[("ARTIFACTS_STATE", "/tmp/artifacts-test-outside-sandbox")]).fails(8, "config");
    w.run_env(&["ls", "--json"], &[("HOME", "/tmp")]).fails(8, "config");
    w.run_env(&["ls", "--json"], &[("ARTIFACTS_SANDBOX", w.root.to_str().unwrap())]).fails(8, "config");
}

#[test]
fn config_defaults_path_show_and_init() {
    let w = World::new();
    // No file at all: every key has a neutral default under the (fake) home.
    let env = [("ARTIFACTS_CONFIG", "")];
    let shown = w.run_env(&["config", "show", "--json"], &env).ok().json();
    let v = &shown["result"]["values"];
    assert_eq!(v["store"]["root"], json!(w.home.join(".local/share/artifacts")));
    assert_eq!(v["store"]["state"], json!(w.home.join(".local/state/artifacts")));
    assert_eq!(v["serve"]["port"], 4848);
    assert_eq!(v["store"]["categories"], json!(["plans", "incidents", "reviews", "designs", "boards", "misc"]));
    assert_eq!(v["harness"]["claude"]["session_env"], json!(["CLAUDE_CODE_SESSION_ID"]));
    assert_eq!(v["check"]["views"], json!({"desktop": 1440, "phone": 390}));
    assert_eq!(shown["result"]["file"], Value::Null);
    // XDG folders are honoured.
    let xdg = [
        ("ARTIFACTS_CONFIG", ""),
        ("XDG_DATA_HOME", w.base.join("xdg-data").to_str().unwrap().to_string().leak() as &str),
        ("XDG_STATE_HOME", w.base.join("xdg-state").to_str().unwrap().to_string().leak() as &str),
    ];
    let v = w.run_env(&["config", "show", "--json"], &xdg).ok().json();
    assert_eq!(v["result"]["values"]["store"]["root"], json!(w.base.join("xdg-data/artifacts")));
    assert_eq!(v["result"]["values"]["store"]["state"], json!(w.base.join("xdg-state/artifacts")));

    // path and init use the default place when ARTIFACTS_CONFIG is not set.
    let mut cmd = w.cmd();
    cmd.env_remove("ARTIFACTS_CONFIG").args(["config", "path"]);
    let out = cmd.output().unwrap();
    let default_file = w.home.join(".config/artifacts/config.toml");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), default_file.to_str().unwrap());
    let mut cmd = w.cmd();
    cmd.env_remove("ARTIFACTS_CONFIG").args(["config", "init"]);
    assert!(cmd.output().unwrap().status.success());
    let written = std::fs::read_to_string(&default_file).unwrap();
    assert_eq!(written, include_str!("../config.example.toml"));
    // init never overwrites.
    std::fs::write(&default_file, "# mine\n").unwrap();
    let mut cmd = w.cmd();
    cmd.env_remove("ARTIFACTS_CONFIG").args(["config", "init", "--json"]);
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(std::fs::read_to_string(&default_file).unwrap(), "# mine\n");
    // The plain form names the source of each value.
    let plain = w.run(&["config", "show"]).ok().stdout.clone();
    assert!(plain.contains(&format!("serve.port = {}  # file", w.port)));
    assert!(plain.contains("history.quiet_seconds = 20  # default"));
}

#[test]
fn the_example_config_is_the_built_in_defaults() {
    let w = World::new();
    let example = include_str!("../config.example.toml");
    let fake_home = "/home/user";
    let home_s = w.home.display().to_string();
    // The example is loaded as a real config file, with its paths under this test's home.
    let file = w.base.join("example.toml");
    std::fs::write(&file, example.replace("~/", &format!("{home_s}/"))).unwrap();
    let from_file =
        w.run_env(&["config", "show", "--json"], &[("ARTIFACTS_CONFIG", file.to_str().unwrap())]).ok().json();
    let defaults = w.run_env(&["config", "show", "--json"], &[("ARTIFACTS_CONFIG", "")]).ok().json();
    assert_eq!(from_file["result"]["values"], defaults["result"]["values"]);
    assert!(!example.contains(fake_home) && !example.contains("/Users/"), "no home path in the example");
}

#[test]
fn i3_i4_instruction_text_is_rendered_from_the_config() {
    let w = World::build(
        "[pages]\nscripts = []\nstyles = [\"https://fonts.example\"]\nfonts = []\n",
        "categories = [\"notes\", \"logs\"]",
    );
    let text = w.run(&["integration", "show", "instructions"]).ok().stdout.clone();
    assert!(text.starts_with("## Artifacts section\n"));
    assert!(text.contains(&format!("http://localhost:{}", w.port)));
    assert!(text.contains("Categories: notes, logs."));
    assert!(text.contains("fonts.example") && !text.contains("cdnjs"));
    for needle in [
        "artifacts new <category> <slug>",
        "artifacts touch <folder>",
        "artifacts check <folder>",
        "artifacts ls [query]",
        "artifacts add <category> <slug>",
        "sandbox",
        "desktop (1440px) and phone (390px)",
        "--if-match <version>",
    ] {
        assert!(text.contains(needle), "{needle}");
    }
    for gone in ["/board", "/prs", "/library", "~/", w.base.to_str().unwrap()] {
        assert!(!text.contains(gone), "{gone} must not be in the text");
    }
    assert_eq!(w.outside(), w.outside());
    assert!(!w.root.exists() && !Path::new(&w.state).exists(), "printing the text changes nothing");
}

#[test]
fn doctor_reports_and_changes_nothing() {
    let w = World::new();
    let dir = w.artifact("plans", "x", "<p>x</p>");
    std::os::unix::fs::symlink(w.base.join("gitconfig"), dir.join("a-link")).unwrap();
    std::fs::create_dir_all(w.root.join("bad name/x")).unwrap();
    std::fs::hard_link(w.base.join("gitconfig"), dir.join("hard.txt")).unwrap();
    let stale = format!(".{}.0123456789ab.tmp", dead_pid());
    std::fs::write(dir.join(&stale), "half").unwrap();
    let before = std::fs::read_to_string(w.state.join("log.jsonl")).unwrap();
    let r = w.run(&["doctor", "--json"]).ok().json();
    let checks = r["result"]["checks"].as_array().unwrap();
    let ids: Vec<&str> = checks.iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            "config",
            "root",
            "state",
            "history",
            "port",
            "browser",
            "links",
            "hard_links",
            "temporary",
            "names",
            "no_meta",
            "limits",
            "meta"
        ]
    );
    assert_eq!(keys(&checks[0]), ["id", "name", "ok", "note"]);
    let find = |id: &str| checks.iter().find(|c| c["id"] == id).unwrap();
    assert_eq!(find("links")["ok"], false);
    assert!(find("links")["note"].as_str().unwrap().contains("plans/x/a-link"));
    assert!(find("names")["note"].as_str().unwrap().contains("bad name"));
    assert_eq!(find("hard_links")["ok"], false);
    assert!(find("hard_links")["note"].as_str().unwrap().contains("plans/x/hard.txt"));
    assert_eq!(find("temporary")["ok"], false);
    assert!(find("temporary")["note"].as_str().unwrap().contains(&format!("plans/x/{stale}")));
    assert!(dir.join(&stale).is_file(), "doctor removes nothing");
    assert_eq!(find("port")["ok"], true);
    assert!(find("port")["note"].as_str().unwrap().contains("nothing listens"));
    assert!(find("history")["note"].as_str().unwrap().contains("not a git repository"));
    assert_eq!(std::fs::read_to_string(w.state.join("log.jsonl")).unwrap(), before);
    assert!(w.run(&["doctor"]).ok().stdout.contains("WARN symbolic links in the store"));
}

#[test]
fn m14_touch_and_doctor_say_when_a_folder_is_past_the_add_limits() {
    let w = World::with_config("[limits]\nadd_file_bytes = 1000\nadd_total_bytes = 5000\nadd_files = 5\n");
    let dir = w.artifact("plans", "x", "<p>x</p>");
    let quiet = w.run(&["touch", "plans/x", "--json"]).ok().json();
    assert!(!quiet["warnings"].as_array().unwrap().iter().any(|x| x["code"] == "over_limit"));
    // Files an agent writes straight into the folder pass no gate; touch warns and still records.
    std::fs::write(dir.join("big.bin"), vec![0u8; 1500]).unwrap();
    let loud = w.run(&["touch", "plans/x", "--json"]).ok().json();
    let warning =
        loud["warnings"].as_array().unwrap().iter().find(|x| x["code"] == "over_limit").expect("a warning").clone();
    assert!(warning["message"].as_str().unwrap().contains("limits.add_file_bytes"), "{warning}");
    let doctor = w.run(&["doctor", "--json"]).ok().json();
    let limits = doctor["result"]["checks"].as_array().unwrap().iter().find(|c| c["id"] == "limits").unwrap().clone();
    assert_eq!(limits["ok"], false);
    assert!(limits["note"].as_str().unwrap().contains("plans/x"), "{limits}");
    std::fs::remove_file(dir.join("big.bin")).unwrap();
    for i in 0..6 {
        std::fs::write(dir.join(format!("f{i}.txt")), "x").unwrap();
    }
    let many = w.run(&["touch", "plans/x", "--json"]).ok().json();
    assert!(many["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["message"].as_str().unwrap().contains("limits.add_files")));
}

#[test]
fn a_refused_write_is_exit_1_permission_with_the_hint() {
    // A harness sandbox that forbids writing under the store: the operating system says no.
    let w = World::new();
    w.artifact("plans", "x", "<p>x</p>");
    let readonly = |path: &Path, on: bool| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(if on { 0o555 } else { 0o755 })).unwrap();
    };
    readonly(&w.root.join("plans/x"), true);
    readonly(&w.root.join("plans"), true);
    readonly(&w.root, true);
    let touch = w.run(&["touch", "plans/x", "--json"]);
    let new = w.run(&["new", "reviews", "y", "--title", "T", "--json"]);
    let rm = w.run(&["rm", "plans/x", "--json"]);
    readonly(&w.root, false);
    readonly(&w.root.join("plans"), false);
    readonly(&w.root.join("plans/x"), false);
    for r in [&touch, &new, &rm] {
        r.fails(1, "permission");
        assert!(r.json()["error"]["hint"].as_str().unwrap().contains("outside the harness sandbox"), "{}", r.stdout);
    }
    assert!(
        w.root.join("plans/x/meta.json").is_file() && !w.root.join("reviews").exists(),
        "nothing was queued or half done"
    );
}

/// Names in a folder that do not start with a dot, sorted.
fn visible(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| !n.starts_with('.'))
        .collect();
    v.sort();
    v
}

fn temp_files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with('.') && n.ends_with(".tmp"))
        .collect();
    v.sort();
    v
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the pause hook, which only debug builds have")]
fn add_two_adds_at_once_leave_one_set_of_files() {
    let w = World::new();
    w.run(&["new", "misc", "both", "--title", "Start"]).ok();
    for set in ["a", "b"] {
        let dir = w.base.join(set);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..20 {
            // Different sizes per set, so a blend shows in the file sizes alone.
            let size = if set == "a" { 10 + i } else { 100 + i };
            std::fs::write(dir.join(format!("f{i:02}.txt")), set.repeat(size)).unwrap();
        }
    }
    // Without the lock the two would interleave: A writes and renames a file every 15 ms, B
    // every 5 ms and starts while A is renaming, so B would win the first files and A the rest.
    let spawn = |set: &str, pause_ms: &str| {
        w.cmd()
            .args(["add", "misc", "both", set, "--title", &format!("From {set}"), "--json"])
            .env("ARTIFACTS_TEST_ADD_PAUSE_MS", pause_ms)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = spawn("a", "15");
    std::thread::sleep(std::time::Duration::from_millis(350));
    let second = spawn("b", "5");
    for child in [first, second] {
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    let dir = w.root.join("misc/both");
    let origin: String = (0..20)
        .map(|i| {
            let text = std::fs::read_to_string(dir.join(format!("f{i:02}.txt"))).unwrap();
            if text.starts_with('a') && text.len() == 10 + i {
                'A'
            } else if text.starts_with('b') && text.len() == 100 + i {
                'B'
            } else {
                '?'
            }
        })
        .collect();
    let title = w.meta("misc/both")["title"].as_str().unwrap().to_string();
    assert!(origin == "A".repeat(20) || origin == "B".repeat(20), "every file from one set, got {origin}");
    assert_eq!(title, format!("From {}", origin.chars().next().unwrap().to_ascii_lowercase()), "{origin}");
    assert!(temp_files(&dir).is_empty());
    assert_eq!(log_ops(&w), ["new", "add", "add"]);
}

#[test]
fn add_refuses_two_sources_that_land_on_one_file() {
    let w = World::new();
    let src = w.base.join("work");
    for (path, text) in [
        ("src1/x.png", "first"),
        ("src2/x.png", "second"),
        ("c1/Data.JSON", "upper"),
        ("c2/data.json", "lower"),
        ("n1/caf\u{e9}.txt", "composed"),
        ("n2/cafe\u{301}.txt", "decomposed"),
        ("n3/caf\u{e8}.txt", "another accent"),
        ("tree/sub/inner.txt", "inner"),
        ("plain/sub", "a file named like the folder"),
        ("m/META.JSON", "{}"),
        ("m/ok.txt", "ok"),
    ] {
        std::fs::create_dir_all(src.join(path).parent().unwrap()).unwrap();
        std::fs::write(src.join(path), text).unwrap();
    }
    let add = |what: &[&str]| {
        let mut args = vec!["add", "misc", "dup"];
        args.extend_from_slice(what);
        args.extend_from_slice(&["--title", "T", "--json"]);
        w.run_with(&args, &[], &src)
    };
    let r = add(&["src1/x.png", "src2/x.png"]);
    r.fails(3, "name_clash");
    assert!(r.json()["error"]["message"].as_str().unwrap().contains("x.png and x.png"));
    add(&["c1/Data.JSON", "c2/data.json"]).fails(3, "name_clash");
    add(&["c1", "c2"]).fails(3, "name_clash"); // the same, from two folder sources
    add(&["n1/caf\u{e9}.txt", "n2/cafe\u{301}.txt"]).fails(3, "name_clash");
    add(&["tree", "plain/sub"]).fails(3, "name_clash"); // a file `sub` and a folder `sub/`
    assert!(!w.root.exists(), "every refusal came before the first byte");
    // Different accents are different names.
    let ok = add(&["n1/caf\u{e9}.txt", "n3/caf\u{e8}.txt"]).ok().json();
    assert_eq!(ok["result"]["copied"].as_array().unwrap().len(), 2);
    // `META.JSON` is the store's own file on a disk that ignores case: skipped, as `meta.json` is.
    let m = w.run_with(&["add", "misc", "dup", "m", "--json"], &[], &src).ok().json();
    assert_eq!(m["result"]["copied"], json!(["ok.txt"]));
    assert!(m["warnings"].as_array().unwrap().iter().any(|x| x["code"] == "meta_skipped"));
    assert_eq!(w.meta("misc/dup")["title"], "T");
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the pause hook, which only debug builds have")]
fn add_killed_while_copying_publishes_nothing_and_the_next_add_cleans_up() {
    let w = World::new();
    let dir = w.artifact("misc", "big", "<p>old</p>");
    let meta_before = std::fs::read(dir.join("meta.json")).unwrap();
    let log_before = log_ops(&w);
    let src = w.base.join("work");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("page.html"), "<p>new</p>").unwrap();
    for i in 0..5 {
        std::fs::write(src.join(format!("part{i}.bin")), vec![b'x'; 4096]).unwrap();
    }
    let mut child = w
        .cmd()
        .args(["add", "misc", "big", "page.html", "part0.bin", "part1.bin", "part2.bin", "part3.bin", "part4.bin"])
        .current_dir(&src)
        .env("ARTIFACTS_TEST_ADD_PAUSE_MS", "400")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Wait until the first file is staged, then kill in the middle of the copy.
    let start = std::time::Instant::now();
    while temp_files(&dir).is_empty() {
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "add never started copying");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
    child.kill().unwrap();
    child.wait().unwrap();
    // The old page is served, nothing new is visible, meta.json and the log are as they were.
    assert_eq!(std::fs::read_to_string(dir.join("index.html")).unwrap(), "<p>old</p>");
    assert_eq!(visible(&dir), ["index.html", "meta.json"]);
    assert_eq!(std::fs::read(dir.join("meta.json")).unwrap(), meta_before);
    assert_eq!(log_ops(&w), log_before);
    let left = temp_files(&dir);
    assert!(!left.is_empty(), "the killed run left its temporary files");
    // The server never serves them, and doctor names them.
    let h = w.handler();
    let mut resp = h.respond(&common::get(&format!("/a/misc/big/{}", left[0])));
    assert_eq!(resp.status, 404);
    let _ = common::body(&mut resp);
    let doctor = w.run(&["doctor", "--json"]).ok().json();
    let temporary =
        doctor["result"]["checks"].as_array().unwrap().iter().find(|c| c["id"] == "temporary").unwrap().clone();
    assert_eq!(temporary["ok"], false);
    assert!(temporary["note"].as_str().unwrap().contains(&format!("misc/big/{}", left[0])));
    // The next add to that artifact removes them.
    let again = w.run_with(&["add", "misc", "big", "part0.bin", "--json"], &[], &src).ok().json();
    assert_eq!(again["result"]["copied"], json!(["part0.bin"]));
    assert!(temp_files(&dir).is_empty(), "{:?}", temp_files(&dir));
    assert_eq!(visible(&dir), ["index.html", "meta.json", "part0.bin"]);
}

#[test]
fn add_checks_the_artifact_folder_before_the_first_byte() {
    let w = World::new();
    let dir = w.artifact("misc", "dest", "<p>x</p>");
    let outside = w.base.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("img")).unwrap();
    std::fs::create_dir_all(dir.join("taken.txt")).unwrap();
    std::fs::write(dir.join("notafolder"), "file").unwrap();
    let src = w.base.join("work");
    for path in ["one/a.txt", "one/img/pic.png", "two/taken.txt", "three/a.txt", "three/notafolder/x.txt"] {
        std::fs::create_dir_all(src.join(path).parent().unwrap()).unwrap();
        std::fs::write(src.join(path), "new").unwrap();
    }
    let before = std::fs::read(dir.join("meta.json")).unwrap();
    // `a.txt` sorts before `img/`: it is not copied either.
    w.run_with(&["add", "misc", "dest", "one", "--json"], &[], &src).fails(5, "symlink");
    w.run_with(&["add", "misc", "dest", "two", "--json"], &[], &src).fails(7, "conflict");
    w.run_with(&["add", "misc", "dest", "three", "--json"], &[], &src).fails(7, "conflict");
    assert_eq!(visible(&dir), ["img", "index.html", "meta.json", "notafolder", "taken.txt"]);
    assert!(temp_files(&dir).is_empty());
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "nothing went through the link");
    assert_eq!(std::fs::read(dir.join("meta.json")).unwrap(), before);
}

#[test]
fn a_linked_meta_json_is_refused_by_touch_new_and_ls() {
    let w = World::new();
    let dir = w.artifact("plans", "linked", "<p>x</p>");
    let outside = w.base.join("outside-meta.json");
    std::fs::write(&outside, "{\"title\": \"outside\"}").unwrap();
    std::fs::remove_file(dir.join("meta.json")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("meta.json")).unwrap();
    w.run(&["touch", "plans/linked", "--title", "Changed", "--json"]).fails(5, "symlink");
    w.run(&["new", "plans", "linked", "--title", "Changed", "--json"]).fails(5, "symlink");
    let src = w.base.join("page.html");
    std::fs::write(&src, "<p>new</p>").unwrap();
    w.run(&["add", "plans", "linked", src.to_str().unwrap(), "--json"]).fails(5, "symlink");
    let ls = w.run(&["ls", "--json"]).ok().json();
    assert_eq!(ls["result"]["rows"], json!([]));
    assert_eq!(ls["result"]["skipped"], json!(["plans/linked"]));
    assert!(ls["warnings"][0]["message"].as_str().unwrap().contains("symbolic link"));
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "{\"title\": \"outside\"}");
    assert!(std::fs::symlink_metadata(dir.join("meta.json")).unwrap().file_type().is_symlink());
}

#[test]
fn titles_and_session_flags_with_control_characters() {
    let w = World::new();
    let evil = "a\u{1b}]0;owned\u{7}b";
    w.run(&["new", "plans", "x", "--title", evil, "--json"]).fails(2, "usage");
    w.run(&["new", "plans", "x", "--title", "T", "--description", evil, "--json"]).fails(2, "usage");
    w.run(&["new", "plans", "x", "--title", "T", "--description", "two\nlines\tand a tab"]).ok();
    w.run(&["touch", "plans/x", "--title", evil, "--json"]).fails(2, "usage");
    w.run(&["new", "plans", "y", "--title", "T", "--session", "a\u{1}b", "--json"]).fails(2, "usage");
    w.run(&["new", "plans", "y", "--title", "T", "--session", &"s".repeat(201), "--json"]).fails(2, "usage");
    w.run(&["new", "plans", "y", "--title", "T", "--harness", "  ", "--json"]).fails(2, "usage");
    assert!(!w.root.join("plans/y").exists());
    // A title that is already in a file (v1, or written by hand) is printed escaped by `ls`.
    let meta = w.root.join("plans/x/meta.json");
    let mut m: Value = serde_json::from_str(&std::fs::read_to_string(&meta).unwrap()).unwrap();
    m["title"] = json!(evil);
    std::fs::write(&meta, serde_json::to_string(&m).unwrap()).unwrap();
    let out = w.run(&["ls"]).ok().stdout.clone();
    assert!(!out.contains('\u{1b}') && !out.contains('\u{7}'), "{out:?}");
    assert!(out.contains("a\\u{1b}]0;owned\\u{7}b"), "{out:?}");
    assert_eq!(w.run(&["ls", "--json"]).ok().json()["result"]["rows"][0]["title"], evil, "JSON keeps the value");
}

/// Whether the disk under `dir` treats `A` and `a` as one name.
fn ignores_case(dir: &Path) -> bool {
    std::fs::write(dir.join("CaseProbe"), "").unwrap();
    let same = dir.join("caseprobe").exists();
    std::fs::remove_file(dir.join("CaseProbe")).unwrap();
    same
}

#[test]
fn on_a_disk_that_ignores_case_the_folder_spelling_is_the_key() {
    let w = World::new();
    if !ignores_case(&w.base) {
        eprintln!("skipped: this disk tells case apart");
        return;
    }
    let made = w.root.join("Docs/ReadMe");
    std::fs::create_dir_all(&made).unwrap();
    std::fs::write(made.join("meta.json"), "{\"title\": \"By hand\", \"updated\": \"2026-01-01T00:00:00Z\"}").unwrap();
    let r = w.run(&["new", "docs", "readme", "--title", "Adopted", "--force", "--json"]).ok().json();
    assert_eq!(r["result"]["path"], "Docs/ReadMe");
    assert_eq!(r["result"]["created"], false);
    let t = w.run(&["touch", "docs/readme", "--json"]).ok().json();
    assert_eq!(t["result"]["path"], "Docs/ReadMe");
    let ls = w.run(&["ls", "--json"]).ok().json();
    assert_eq!(ls["result"]["rows"][0]["path"], "Docs/ReadMe");
    let log = std::fs::read_to_string(w.state.join("log.jsonl")).unwrap();
    assert!(log.lines().all(|l| l.contains("\"path\":\"Docs/ReadMe\"")), "{log}");
    let rm = w.run(&["rm", "docs/readme", "--json"]).ok().json();
    assert_eq!(rm["result"]["path"], "Docs/ReadMe");
    assert!(rm["result"]["trash"].as_str().unwrap().ends_with("Z-Docs__ReadMe"));
    // Either spelling brings it back, spelled as it was.
    let back = w.run(&["restore", "Docs/ReadMe", "--json"]).ok().json();
    assert_eq!(back["result"]["path"], "Docs/ReadMe");
    assert_eq!(visible(&w.root.join("Docs")), ["ReadMe"]);
    w.run(&["rm", "Docs/ReadMe"]).ok();
    let back = w.run(&["restore", "docs/readme", "--json"]).ok().json();
    assert_eq!(back["result"]["path"], "Docs/ReadMe");
    assert_eq!(visible(&w.root), ["Docs"]);
    assert_eq!(visible(&w.root.join("Docs")), ["ReadMe"]);
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the pause hook, which only debug builds have")]
fn v5_if_match_is_checked_and_written_under_one_lock() {
    // An `add --if-match 1` that holds the artifact's lock while it copies, and a
    // `touch --if-match 1` that starts in the middle: the touch waits for the lock, then sees
    // the version the add recorded and refuses, so neither overwrites the other.
    let w = World::new();
    let a = [("ARTIFACTS_HARNESS", "claude"), ("ARTIFACTS_SESSION", "aaaa1111-session")];
    let b = [("ARTIFACTS_HARNESS", "codex"), ("ARTIFACTS_SESSION", "bbbb2222-thread")];
    w.run_env(&["new", "plans", "x", "--title", "T"], &a).ok();
    let src = w.base.join("many");
    std::fs::create_dir_all(&src).unwrap();
    for i in 0..10 {
        std::fs::write(src.join(format!("f{i}.txt")), "a").unwrap();
    }
    let add = w
        .cmd()
        .args(["add", "plans", "x", src.to_str().unwrap(), "--if-match", "1", "--json"])
        .envs(a)
        .env("ARTIFACTS_TEST_ADD_PAUSE_MS", "60")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(250));
    let touch = w.run_env(&["touch", "plans/x", "--if-match", "1", "--title", "B", "--json"], &b);
    let out = add.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    touch.fails(7, "stale");
    let m = w.meta("plans/x");
    assert_eq!((m["version"].as_u64(), m["title"].as_str()), (Some(2), Some("T")), "{m}");
    assert_eq!(log_ops(&w), ["new", "add"]);
}

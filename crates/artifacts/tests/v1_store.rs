//! A store built the way the v1 source writes one: the
//! Rust tool reads it where it lies. v1 may not be run and no v1 store is on this machine, so
//! the fixtures are written from the source, one case per row.

mod common;
use artifacts::{Key, Made};
use common::{get, text, World};
use serde_json::{json, Value};

/// What `cmd_new` + `cmd_touch` of v1 leave behind: `json.dumps(meta, indent=2, ensure_ascii=False) + '\n'`.
const V1_FULL: &str = r#"{
  "title": "Widget review",
  "description": "Findings on the widget change",
  "category": "reviews",
  "created": "2026-03-01T09:00:00Z",
  "updated": "2026-03-02T10:30:00Z",
  "harness": "claude",
  "source": "local",
  "claude_url": "https://claude.example/artifact/abc",
  "session": {
    "id": "0b5c1a2f-1111-2222-3333-444444444444",
    "cwd": "/home/user/worktrees/app/widget",
    "confidence": "published",
    "resume": "cd /home/user/worktrees/app/widget && claude --resume 0b5c1a2f-1111-2222-3333-444444444444"
  },
  "sessions": [
    {
      "id": "0b5c1a2f-1111-2222-3333-444444444444",
      "cwd": "/home/user/worktrees/app/widget",
      "first_seen": "2026-03-01T09:00:00Z",
      "evidence": [
        "created"
      ]
    },
    {
      "id": "thread-77",
      "cwd": "/home/user/app",
      "first_seen": "2026-03-02T10:30:00Z",
      "evidence": [
        "updated"
      ]
    }
  ]
}
"#;

fn put(w: &World, path: &str, meta: Option<&str>, index: Option<&str>) {
    let dir = w.root.join(path);
    std::fs::create_dir_all(&dir).unwrap();
    if let Some(m) = meta {
        std::fs::write(dir.join("meta.json"), m).unwrap();
    }
    if let Some(i) = index {
        std::fs::write(dir.join("index.html"), i).unwrap();
    }
}

fn v1_store() -> World {
    let w = World::new();
    put(&w, "reviews/widget-review", Some(V1_FULL), Some("<!doctype html><title>W</title><h1>Widget</h1>"));
    put(&w, "plans/minimal", Some("{\"title\": \"Only a title\"}"), Some("<p>minimal</p>"));
    put(&w, "plans/extra-keys", Some("{\n  \"title\": \"Imported\",\n  \"imported\": true,\n  \"source\": \"claude\",\n  \"updated\": \"2026-02-01T00:00:00Z\",\n  \"future\": {\"a\": [1, 2]}\n}\n"), Some("<p>x</p>"));
    put(&w, "plans/not-json", Some("this is not json"), Some("<p>still served</p>"));
    put(&w, "plans/no-meta", None, Some("<p>no meta</p>"));
    put(&w, "plans/no-index", Some("{\"title\": \"Files only\", \"updated\": \"2026-01-01T00:00:00Z\"}"), None);
    put(
        &w,
        "archive/outside-the-list",
        Some("{\"title\": \"Old category\", \"updated\": \"2025-12-01T00:00:00Z\"}"),
        Some("<p>a</p>"),
    );
    put(
        &w,
        "Old_Reports/v1.2-Final",
        Some("{\"title\": \"Capitals and dots\", \"updated\": \"2025-11-01T00:00:00Z\"}"),
        Some("<p>caps</p>"),
    );
    w
}

#[test]
fn m2_m3_a_v1_store_is_listed_as_it_lies() {
    let w = v1_store();
    let j = w.run(&["ls", "--json"]).ok().json();
    let rows = j["result"]["rows"].as_array().unwrap();
    let paths: Vec<&str> = rows.iter().map(|r| r["path"].as_str().unwrap()).collect();
    // Newest first by `updated`, else `created`; no date at all sorts last.
    assert_eq!(
        paths,
        [
            "reviews/widget-review",
            "plans/extra-keys",
            "plans/no-index",
            "archive/outside-the-list",
            "Old_Reports/v1.2-Final",
            "plans/minimal"
        ]
    );
    assert_eq!(j["result"]["skipped"], json!(["plans/not-json"]));
    let full = &rows[0];
    assert_eq!(full["title"], "Widget review");
    assert_eq!(full["harness"], "claude");
    assert_eq!(full["has_index"], true);
    assert_eq!(full["url"], format!("http://localhost:{}/a/reviews/widget-review/", w.port));
    assert_eq!(full["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(
        full["links"],
        json!({"claude.ai": "https://claude.example/artifact/abc"}),
        "a v1 claude_url reads as that link"
    );
    let by = |p: &str| rows.iter().find(|r| r["path"] == p).unwrap().clone();
    assert_eq!(by("plans/no-index")["has_index"], false);
    assert_eq!(by("plans/minimal")["updated"], "");
    assert_eq!(by("plans/minimal")["sessions"], json!([]));
    assert_eq!(by("Old_Reports/v1.2-Final")["category"], "Old_Reports");
    assert_eq!(by("Old_Reports/v1.2-Final")["url"], format!("http://localhost:{}/a/Old_Reports/v1.2-Final/", w.port));
    // The plain form, as v1 printed it.
    let plain = w.run(&["ls"]).ok().stdout.clone();
    assert_eq!(plain.lines().next().unwrap(), format!("2026-03-02  {:<55} Widget review", "reviews/widget-review"));
}

#[test]
fn x2_every_v1_address_still_opens_the_same_page() {
    let w = v1_store();
    let h = w.handler();
    for (path, needle) in [
        ("/a/reviews/widget-review/", "<h1>Widget</h1>"),
        ("/a/plans/minimal/", "<p>minimal</p>"),
        ("/a/plans/not-json/", "<p>still served</p>"),
        ("/a/plans/no-meta/", "<p>no meta</p>"),
        ("/a/archive/outside-the-list/", "<p>a</p>"),
        ("/a/Old_Reports/v1.2-Final/", "<p>caps</p>"),
        ("/a/Old_Reports/v1.2-Final/index.html", "<p>caps</p>"),
    ] {
        let mut r = h.respond(&get(path));
        assert_eq!(r.status, 200, "{path}");
        assert!(text(&mut r).contains(needle), "{path}");
    }
    assert_eq!(h.respond(&get("/a/plans/no-index/")).status, 404);
    assert_eq!(h.respond(&get("/a/plans/no-index/meta.json")).status, 200, "files of the folder are served as files");
    // Names v1 accepted keep working for the commands too.
    assert_eq!(
        w.run(&["url", "Old_Reports/v1.2-Final"]).ok().stdout.trim(),
        format!("http://localhost:{}/a/Old_Reports/v1.2-Final/", w.port)
    );
    w.run(&["touch", "archive/outside-the-list"]).ok();
}

#[test]
fn m3_m9_the_first_touch_of_a_v1_file_only_adds() {
    let w = v1_store();
    w.run(&["touch", "reviews/widget-review", "--session", "new-session", "--harness", "codex"]).ok();
    let text = std::fs::read_to_string(w.root.join("reviews/widget-review/meta.json")).unwrap();
    let before: Value = serde_json::from_str(V1_FULL).unwrap();
    let after: Value = serde_json::from_str(&text).unwrap();
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    let mut want = keys(&before);
    want.extend(["version".to_string(), "versions".to_string()]);
    assert_eq!(keys(&after), want, "no key moved; the version goes at the end");
    assert_eq!(after["version"], 1, "a v1 file is at version 0 until its first touch");
    assert_eq!(
        after["versions"],
        json!([{"n": 1, "at": after["updated"], "op": "touch", "harness": "codex", "session": "new-session"}])
    );
    for (k, v) in before.as_object().unwrap() {
        if k != "updated" && k != "sessions" {
            assert_eq!(&after[k], v, "{k} is untouched");
        }
    }
    assert_ne!(after["updated"], before["updated"]);
    let sessions = after["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 3);
    assert_eq!(sessions[..2], before["sessions"].as_array().unwrap()[..], "v1's entries are kept as they were");
    assert_eq!(sessions[2]["id"], "new-session");
    assert_eq!(after["session"], before["session"], "`session` stays the first session that published");
    // The untouched parts keep their bytes, so v1 can still read the file.
    let head = V1_FULL.split("  \"updated\"").next().unwrap();
    assert!(text.starts_with(head));
    assert!(text.contains("      \"evidence\": [\n        \"created\"\n      ]\n"));
    // A v1 session touching again gains the `updated` evidence and nothing else changes shape.
    w.run(&["touch", "reviews/widget-review", "--session", "0b5c1a2f-1111-2222-3333-444444444444"]).ok();
    let m = w.meta("reviews/widget-review");
    assert_eq!(m["sessions"][0]["evidence"], json!(["created", "updated"]));
    assert_eq!(m["sessions"].as_array().unwrap().len(), 3);
    // extra keys survive, in their order
    w.run(&["touch", "plans/extra-keys"]).ok();
    let m = w.meta("plans/extra-keys");
    assert_eq!(keys(&m), ["title", "imported", "source", "updated", "future", "version", "versions"]);
    assert_eq!(
        (m["imported"].clone(), m["source"].clone(), m["future"].clone()),
        (json!(true), json!("claude"), json!({"a": [1, 2]}))
    );
}

#[test]
fn x4_made_by_answers_what_a_session_made() {
    let w = v1_store();
    w.run_env(
        &["new", "designs", "herd-made", "--title", "By a herd session"],
        &[("HERD_SESSION", "s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"), ("CLAUDE_CODE_SESSION_ID", "cc-9")],
    )
    .ok();
    let store = w.store();
    let made = store.made_by(&["0b5c1a2f-1111-2222-3333-444444444444"]).unwrap();
    assert_eq!(
        made,
        [Made {
            path: "reviews/widget-review".into(),
            title: "Widget review".into(),
            updated_at: "2026-03-02T10:30:00Z".into()
        }]
    );
    assert_eq!(store.made_by(&["thread-77"]).unwrap().len(), 1, "a session that only updated it");
    // As an id or as `herd`; several ids at once (herd's id and the harness's).
    let by_herd = store.made_by(&["s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"]).unwrap();
    assert_eq!(by_herd.len(), 1);
    assert_eq!((by_herd[0].path.as_str(), by_herd[0].title.as_str()), ("designs/herd-made", "By a herd session"));
    assert_eq!(by_herd[0].updated_at, w.meta("designs/herd-made")["updated"].as_str().unwrap());
    assert_eq!(store.made_by(&["cc-9"]).unwrap(), by_herd);
    let both = store.made_by(&["cc-9".to_string(), "thread-77".to_string()]).unwrap();
    assert_eq!(
        both.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(),
        ["designs/herd-made", "reviews/widget-review"],
        "newest first"
    );
    assert!(store.made_by(&["nobody"]).unwrap().is_empty());
    assert!(store.made_by(&[""]).unwrap().is_empty());
    assert!(store.made_by::<&str>(&[]).unwrap().is_empty());
    // The CLI twin.
    let j = w.run(&["ls", "--session", "thread-77", "--json"]).ok().json();
    let row = &j["result"]["rows"][0];
    assert_eq!(
        (row["path"].as_str(), row["title"].as_str(), row["updated"].as_str()),
        (Some("reviews/widget-review"), Some("Widget review"), Some("2026-03-02T10:30:00Z"))
    );
    assert_eq!(
        store.url(&Key::new("reviews", "widget-review").unwrap()),
        format!("http://localhost:{}/a/reviews/widget-review/", w.port)
    );
}

#[test]
fn m10_a_long_running_process_reads_a_file_again_only_when_it_changed() {
    let w = v1_store();
    let store = w.store();
    let first = store.list().unwrap();
    assert_eq!(first.artifacts.len(), 6);
    assert_eq!(first.skipped.len(), 1);
    // Unchanged: the same answer, the skipped one included (its failure is remembered too).
    let again = store.list().unwrap();
    assert_eq!(again.artifacts.len(), 6);
    assert_eq!(again.skipped, first.skipped);
    assert!(again.skipped[0].reason.contains("not JSON"), "{:?}", again.skipped);
    // A change through the tool, a change by hand, a repair and a removal are all seen.
    w.run(&["touch", "plans/minimal", "--title", "Renamed"]).ok();
    std::fs::write(
        w.root.join("plans/not-json/meta.json"),
        "{\"title\": \"Repaired\", \"updated\": \"2030-01-01T00:00:00Z\"}",
    )
    .unwrap();
    std::fs::rename(w.root.join("plans/no-index"), w.base.join("moved-away")).unwrap();
    put(&w, "misc/brand-new", Some("{\"title\": \"New\"}"), None);
    let third = store.list().unwrap();
    assert!(third.skipped.is_empty());
    assert_eq!(third.artifacts[0].title(), "Repaired");
    let titles: Vec<&str> = third.artifacts.iter().map(|a| a.title()).collect();
    assert!(titles.contains(&"Renamed") && titles.contains(&"New") && !titles.contains(&"Files only"), "{titles:?}");
    assert_eq!(third.artifacts.len(), 7);
}

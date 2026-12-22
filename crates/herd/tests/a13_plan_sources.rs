//! Plan sources (profile.md section 2): herdd reads the plan
//! folders of the acknowledged profile's `[[plans]]` entry into plans and items, again when a
//! note changes, and writes each plan's status file. herdd, the real CLI and the fake herdr
//! in one process per test; the notes are synthetic and live in the test's scratch
//! directory, which the test profile names as its plan source and its write root.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use herd_store::model::Item;
use herdr_client::fake::FakeHerdr;
use serde_json::Value;

const W1_SID: &str = "1b1b1b1b-1111-4222-8333-444444444444";
const WAIT: Duration = Duration::from_secs(15);

/// The plan source of the test profile: `scratch/notes/plans`.
fn source(r: &Rig) -> PathBuf {
    r.scratch.path().join("notes/plans").canonicalize().unwrap()
}

fn note(fm: &str, body: &str) -> String {
    format!("---\n{fm}\n---\n{body}")
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

async fn item(r: &Rig, id: &str) -> Option<Item> {
    let id = id.to_string();
    r.d().store().read(move |v| v.item(&id)).await.unwrap()
}

/// Waits until the item exists and `f` holds for it.
async fn until_item(r: &Rig, id: &str, what: &str, f: impl Fn(&Item) -> bool) -> Item {
    let mut last = None;
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        if let Some(i) = item(r, id).await {
            if f(&i) {
                return i;
            }
            last = Some(i);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {id}: {what}; last {last:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn until_file(r: &Rig, path: &Path, what: &str, f: impl Fn(&str) -> bool) -> String {
    let p = path.to_path_buf();
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        if let Ok(t) = std::fs::read_to_string(&p) {
            if f(&t) {
                return t;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {}: {what}; it holds {:?}",
            p.display(),
            std::fs::read_to_string(&p).ok()
        );
        let _ = r;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn notices(r: &Rig, kind: &str) -> Vec<String> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == kind)
        .map(|p| p["text"].as_str().unwrap_or("").to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a13_a_new_note_becomes_an_item_an_edit_updates_it_and_the_status_file_follows() {
    let r = Rig::ready().await;
    let plan = source(&r).join("Widget Rollout");
    write(
        &plan.join("Widget Rollout.md"),
        &note("title: Widget Rollout\nslug: wr", "# Widget Rollout\n"),
    );
    let pr1 = plan.join("PR 1 - Core.md");
    let pr1_text = note(
        "title: PR 1 - Core\nid: 1\nrepo: widgets\ndepends_on: none",
        "# PR 1\n\nThe plan for the core.\n",
    );
    write(&pr1, &pr1_text);
    // A note herd reads into an item: no command, herdd's own observation.
    let i = until_item(&r, "wr/1", "created", |_| true).await;
    assert_eq!(i.title, "PR 1 - Core");
    assert_eq!(i.state.as_str(), "todo");
    assert_eq!(i.repo.as_deref(), Some("example-org/widgets"));
    assert_eq!(i.note_path.as_deref(), Some(path_str(&pr1).as_str()));
    let created = r
        .events()
        .await
        .into_iter()
        .find(|e| e.kind == "item.created" && e.item_id.as_deref() == Some("wr/1"))
        .unwrap();
    assert_eq!(created.actor_kind, "herdd");
    assert_eq!(created.cause, None);
    assert_eq!(created.payload.to_value()["source"], "notes");
    // The status file: herd's header, the plan, the item; `file.written` for it.
    let status = plan.join("_status.md");
    let text = until_file(&r, &status, "the item row", |t| {
        t.contains("| PR 1 - Core | todo |")
    })
    .await;
    assert!(
        text.starts_with("<!-- herd generated file (machine "),
        "{text}"
    );
    assert!(text.contains("# Widget Rollout: status"), "{text}");
    r.until("file.written", WAIT, || async {
        r.events().await.iter().any(|e| {
            e.kind == "file.written"
                && e.plan_id.as_deref() == Some("wr")
                && e.payload.to_value()["path"] == Value::String(path_str(&status))
        })
    })
    .await;
    // A sync conflict copy naming the same key is skipped, not read as a second note.
    write(
        &plan.join("PR 1 - Core (Conflicted copy 2026-11-29).md"),
        &note("title: PR 1 - a stale copy\nid: 1", ""),
    );
    // An edit: the title and repo follow, the status file too.
    let pr1_text = note(
        "title: PR 1 - Core Widgets\nid: 1\nrepo: other-org/gadgets\ndepends_on: none",
        "# PR 1\n",
    );
    write(&pr1, &pr1_text);
    until_item(&r, "wr/1", "retitled", |i| i.title == "PR 1 - Core Widgets").await;
    assert_eq!(
        item(&r, "wr/1").await.unwrap().repo.as_deref(),
        Some("other-org/gadgets")
    );
    until_file(&r, &status, "the new title", |t| {
        t.contains("| PR 1 - Core Widgets | todo |")
    })
    .await;
    let text = std::fs::read_to_string(&status).unwrap();
    assert!(
        !text.contains("stale copy") && !text.contains("more than one note"),
        "{text}"
    );
    // A report goes into the store and the status file; the note is never touched.
    let out = r
        .herd_in(None, None, Some(b"The core is in.\n"), &["report", "wr/1"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    until_file(&r, &status, "the report", |t| {
        t.contains("> The core is in.")
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(&pr1).unwrap(),
        pr1_text,
        "the note is untouched"
    );
    // No temporary file is left in the plan folder; the status file is never read as a note.
    let names: Vec<String> = std::fs::read_dir(&plan)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| !n.starts_with('.')), "{names:?}");
    let items = r
        .d()
        .store()
        .read(|v| {
            v.items(&herd_store::model::ItemFilter {
                plan: Some("wr".into()),
                states: vec![],
            })
        })
        .await
        .unwrap();
    assert_eq!(items.len(), 1, "{items:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a13_a_removed_note_keeps_its_item_and_raises_one_notice() {
    let r = Rig::ready().await;
    let plan = source(&r).join("Widget Rollout");
    let pr2 = plan.join("PR 2 - Edges.md");
    write(&pr2, &note("title: PR 2 - Edges\nid: 2", ""));
    until_item(&r, "wr/2", "created", |_| true).await;
    std::fs::remove_file(&pr2).unwrap();
    let i = until_item(&r, "wr/2", "note_lost", |i| {
        i.extra.to_value()["note_lost"] == "removed"
    })
    .await;
    assert_eq!(i.state.as_str(), "todo", "never deleted");
    r.until("the notice", WAIT, || async {
        !notices(&r, "note_lost").await.is_empty()
    })
    .await;
    // It stays one notice while the note stays away, and the status file says it.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let n = notices(&r, "note_lost").await;
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0].contains("wr/2") && n[0].contains("herd keeps the item"),
        "{n:?}"
    );
    until_file(&r, &plan.join("_status.md"), "the loss", |t| {
        t.contains("- 2: its note \"PR 2 - Edges.md\" removed. herd keeps the item.")
    })
    .await;
    // The note comes back: the mark goes.
    write(&pr2, &note("title: PR 2 - Edges\nid: 2", ""));
    until_item(&r, "wr/2", "note back", |i| {
        i.extra.to_value().get("note_lost").is_none()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a13_a_note_that_keeps_changing_is_read_once_it_settles() {
    let fake = FakeHerdr::start().await.expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_with(fake).await;
    // Two reads 300 ms apart: a note a sync client rewrites every few milliseconds never
    // reads the same twice.
    r.timings.note_settle = Duration::from_millis(300);
    r.start().await;
    r.ack_all().await;
    let plan = source(&r).join("Widget Rollout");
    let pr3 = plan.join("PR 3 - Docs.md");
    write(&pr3, &note("title: churn 0\nid: 3", ""));
    let stop = Arc::new(AtomicBool::new(false));
    let churn = {
        let (stop, pr3) = (stop.clone(), pr3.clone());
        std::thread::spawn(move || {
            let mut n = 1u64;
            while !stop.load(Ordering::SeqCst) {
                std::fs::write(&pr3, note(&format!("title: churn {n}\nid: 3"), "")).unwrap();
                n += 1;
                std::thread::sleep(Duration::from_millis(3));
            }
        })
    };
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        item(&r, "wr/3").await.is_none(),
        "a changing note is not read"
    );
    stop.store(true, Ordering::SeqCst);
    churn.join().unwrap();
    write(&pr3, &note("title: PR 3 - Docs\nid: 3", ""));
    let i = until_item(&r, "wr/3", "read once settled", |_| true).await;
    assert_eq!(i.title, "PR 3 - Docs");
    let churned = r
        .events()
        .await
        .into_iter()
        .any(|e| e.payload.to_value().to_string().contains("churn"));
    assert!(!churned, "no half-written version reached the store");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a13_a_status_file_outside_every_write_root_is_refused_with_a_notice() {
    let fake = FakeHerdr::start().await.expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set(
            "profile.toml",
            "paths.write_roots",
            Vec::<String>::new().into(),
        )
    })
    .await;
    r.start().await;
    r.ack_all().await;
    let plan = source(&r).join("Widget Rollout");
    write(
        &plan.join("PR 1 - Core.md"),
        &note("title: PR 1 - Core\nid: 1", ""),
    );
    // The item is read; the status file is not written.
    until_item(&r, "wr/1", "created", |_| true).await;
    r.until("the refusal", WAIT, || async {
        !notices(&r, "status_file").await.is_empty()
    })
    .await;
    let n = notices(&r, "status_file").await;
    assert!(n[0].contains("not under a write root"), "{n:?}");
    assert!(!plan.join("_status.md").exists());
    assert!(!r.kinds().await.contains(&"file.written".to_string()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a13_item_add_coexists_with_the_plan_source() {
    let r = Rig::ready().await;
    let root = source(&r);
    let plan = root.join("Widget Rollout");
    let hub = "---\ntitle: Widget Rollout\nplanner: wr-planner\nplanner_session: 0a0a0a0a-1111-4222-8333-444444444444\nslug: wr\n---\n";
    let pr1 = format!(
        "---\ntitle: PR 1 - Core\ndepends_on: none\nprs:\n  - id: 1\n    repo: widgets\n    pr: \"widgets#11\"\n    worker: wr-pr1\n    session: {W1_SID}\n    status: merged\n    started: \"2026-01-02T10:00Z\"\n---\n\n## Worker report: PR 1 (2026-01-03)\n\nCore landed.\n"
    );
    write(&plan.join("Widget Rollout.md"), hub);
    write(&plan.join("PR 1 - Core.md"), &pr1);
    // The plan source brings the merged entry with its worker and its report, once each.
    let i = until_item(&r, "wr/1", "created", |_| true).await;
    assert_eq!(i.state.as_str(), "done");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let workers = r
        .sessions()
        .await
        .into_iter()
        .filter(|s| s.harness_session_id.as_deref() == Some(W1_SID))
        .count();
    assert_eq!(workers, 1);
    let reports = r.d().store().read(|v| v.reports("wr/1")).await.unwrap();
    assert_eq!(reports.len(), 1);
    // `herd item add` makes an item before its note exists; the note then adopts it.
    let out = r
        .herd(
            None,
            None,
            &[
                "item", "add", "wr", "5", "--title", "five", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let pr5 = plan.join("PR 5 - Five.md");
    write(
        &pr5,
        &note(
            "title: PR 5 - Five\nid: 5\nrepo: widgets\ndepends_on: [1]",
            "",
        ),
    );
    let i = until_item(&r, "wr/5", "adopted", |i| i.note_path.is_some()).await;
    assert_eq!(i.title, "PR 5 - Five");
    assert_eq!(i.done_rule.as_str(), "manual", "the row item add made");
    let deps = r.d().store().read(|v| v.deps("wr/5")).await.unwrap();
    assert_eq!(deps.len(), 1);
    assert_eq!(deps[0].depends_on, "wr/1");
    // The status file shows the imported item, its worker, the report and the edge.
    let text = until_file(&r, &plan.join("_status.md"), "both items", |t| {
        t.contains("| PR 5 - Five |") && t.contains("- 5 after 1 (done)")
    })
    .await;
    assert!(
        text.contains("| PR 1 - Core | done | example-org/widgets | #11 | wr-pr1, lost |  |"),
        "{text}"
    );
    assert!(text.contains("> Core landed."), "{text}");
}

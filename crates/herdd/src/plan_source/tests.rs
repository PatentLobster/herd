//! The plan source's rules on synthetic notes: the note parsing, the mapping of a folder,
//! the apply against a real store, and the status file (rendering, the write-root rule, the
//! atomic write).

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use herd_protocol::{DoneRule, ItemState, Verdict};
use herd_store::model::{Item, NewItem, NewPlan, Origin};
use herd_store::{OpenOptions, Store};

use super::*;
use crate::notes::{depends_on, glob_match, note_item, Deps, Opts};
use crate::status::{self, Put};

const DIR: &str = "/notes/plans/Widget Rollout";
const PLANNER_SID: &str = "0a0a0a0a-1111-4222-8333-444444444444";
const W1_SID: &str = "1b1b1b1b-1111-4222-8333-444444444444";

const HUB: &str = "---\ntitle: Widget Rollout\nplanner: wr-planner\nplanner_session: 0a0a0a0a-1111-4222-8333-444444444444\nslug: wr\n---\n\n# Widget Rollout\n";

fn opts() -> Opts {
    Opts {
        default_owner: Some("example-org".into()),
        skip: vec!["*conflict*".into()],
        hub: "{plan}.md".into(),
    }
}

fn fm(body: &str) -> String {
    format!("---\n{body}\n---\n# Note\n")
}

/// A new-style note: `id` and static fields.
fn new_note(id: &str, title: &str, extra: &str) -> String {
    fm(&format!("title: {title}\nid: {id}\n{extra}"))
}

/// A v1 note with one entry.
fn v1_note(title: &str, entry: &str, body: &str) -> String {
    format!("---\ntitle: {title}\ndepends_on: none\nprs:\n{entry}---\n{body}")
}

fn v1_entry_1(status: &str) -> String {
    format!(
        "  - id: 1\n    repo: widgets\n    ticket: ACME-1\n    pr: \"widgets#11\"\n    branch: user/acme-1-core\n    worker: wr-pr1\n    session: {W1_SID}\n    status: {status}\n    started: \"2026-01-02T10:00Z\"\n    updated: \"2026-01-03T11:30Z\"\n    review: MERGE\n"
    )
}

fn notes_of(list: &[(&str, &str)]) -> BTreeMap<String, String> {
    list.iter()
        .map(|(n, t)| (n.to_string(), t.to_string()))
        .collect()
}

fn input(list: &[(&str, &str)]) -> ApplyInput {
    let n = notes_of(list);
    ApplyInput {
        folder: DIR.into(),
        mapped: map_folder(Path::new(DIR), &n, &[], &opts()),
        files: n.keys().cloned().collect(),
        ..ApplyInput::default()
    }
}

struct Db {
    store: Store,
    _dir: Box<dyn std::any::Any + Send>,
}

fn db() -> Db {
    let dir = herd_testkit::test_dir();
    let (store, _) = Store::open(OpenOptions::new(
        dir.path().join("herd.db"),
        "7f3a9c21",
        "example",
    ))
    .unwrap();
    Db {
        store,
        _dir: Box::new(dir),
    }
}

impl Db {
    fn apply(&self, inp: ApplyInput) -> Applied {
        let r = self
            .store
            .write(Origin::herdd(), move |tx| apply(tx, &inp))
            .wait();
        match r {
            Ok(a) => a,
            Err(RecErr::Store(e)) => panic!("store: {e}"),
            Err(RecErr::Body(b)) => panic!("body: {}", b.message),
            Err(RecErr::DryRun(_)) => panic!("dry run"),
        }
    }

    fn item(&self, id: &str) -> Option<Item> {
        let id = id.to_string();
        self.store.read(move |v| v.item(&id)).wait().unwrap()
    }

    fn extra(&self, id: &str) -> serde_json::Value {
        self.item(id).expect("item").extra.to_value()
    }

    fn deps(&self, id: &str) -> Vec<(String, Option<String>)> {
        let id = id.to_string();
        self.store
            .read(move |v| v.deps(&id))
            .wait()
            .unwrap()
            .into_iter()
            .map(|d| (d.depends_on, d.note))
            .collect()
    }

    fn events(&self) -> Vec<herd_store::model::Event> {
        self.store
            .read(|v| {
                v.events(
                    &herd_store::model::EventQuery::since(herd_protocol::Since::Zero).limit(1000),
                )
            })
            .wait()
            .unwrap()
            .events
    }
}

// ------------------------------------------------------------------ note parsing

#[test]
fn depends_on_is_structured_only_where_it_lists_item_keys() {
    let d = |body: &str| depends_on(body);
    assert_eq!(d("title: x"), Deps::Absent);
    assert_eq!(d("depends_on:"), Deps::Absent);
    assert_eq!(d("depends_on: []"), Deps::Absent);
    assert_eq!(d("depends_on: 3a"), Deps::Keys(vec!["3a".into()]));
    assert_eq!(
        d("depends_on: 3a, 3b"),
        Deps::Keys(vec!["3a".into(), "3b".into()])
    );
    assert_eq!(
        d("depends_on: [3a, \"other/7\"]"),
        Deps::Keys(vec!["3a".into(), "other/7".into()])
    );
    assert_eq!(
        d("depends_on:\n  - 1\n  - '2b'\nnext: x"),
        Deps::Keys(vec!["1".into(), "2b".into()])
    );
    // `none` is kept as the import keeps it, as text with no edge.
    assert_eq!(d("depends_on: none"), Deps::Text("none".into()));
    // Free text, as planners write it: kept, never parsed.
    for text in [
        "PR 1 applied (done, example-org/widgets#13)",
        "PR 1a, PR 4417",
        "none (PR 2 merged first)",
    ] {
        assert_eq!(
            d(&format!("depends_on: {text}")),
            Deps::Text(text.into()),
            "{text}"
        );
    }
    assert_eq!(
        d("depends_on:\n  - PR 1 merged\n  - 2b"),
        Deps::Text("PR 1 merged, 2b".into())
    );
}

#[test]
fn a_note_names_an_item_by_id_with_static_fields_only() {
    let mut un = Vec::new();
    let ni = note_item(
        "PR 3 - Edges.md",
        &fm("title: PR 3 - Edges\nid: 3\nrepo: widgets\nticket: ACME-3\nkind: direct\ndepends_on: [1, 2]\nstatus: merged\ntrack: Wave 1"),
        &opts(),
        &mut un,
    )
    .expect("an item note");
    assert_eq!(ni.key, "3");
    assert_eq!(ni.title, "PR 3 - Edges");
    assert_eq!(ni.repo.as_deref(), Some("example-org/widgets"));
    assert_eq!(ni.ticket.as_deref(), Some("ACME-3"));
    assert_eq!(ni.done_rule, DoneRule::CommitOnDefault);
    assert_eq!(ni.deps, Deps::Keys(vec!["1".into(), "2".into()]));
    assert!(un.is_empty(), "{un:?}");
    // No id: not an item note; the title falls back to the file name.
    assert!(note_item("Context.md", &fm("title: c"), &opts(), &mut un).is_none());
    let ni = note_item("PR 4 - Rest.md", &fm("id: 4"), &opts(), &mut un).unwrap();
    assert_eq!(
        (ni.title.as_str(), ni.done_rule),
        ("PR 4 - Rest", DoneRule::PrMerged)
    );
    // A repo that is no repository is kept as text.
    let ni = note_item(
        "M1.md",
        &fm("id: m1\nrepo: none (by hand)\nkind: task"),
        &opts(),
        &mut un,
    )
    .unwrap();
    assert_eq!(
        (ni.repo, ni.repo_text.as_deref()),
        (None, Some("none (by hand)"))
    );
    assert_eq!(un.len(), 1, "{un:?}");
    // What is not read as an item says why.
    let mut un = Vec::new();
    for (text, why) in [
        (fm("id: 3\nprs:\n  - id: 3\n"), "prs: block"),
        (fm("id: \"3 b\""), "not an item key"),
        (fm("id: 5\nkind: epic"), "kind \"epic\""),
    ] {
        assert!(
            note_item("x.md", &text, &opts(), &mut un).is_none(),
            "{text}"
        );
        assert!(un.last().unwrap().contains(why), "{un:?}");
    }
}

#[test]
fn skip_patterns_ignore_case_so_sync_conflict_copies_are_skipped() {
    for name in [
        "PR 1 (conflict 2026-11-29).md",
        "PR 1 (Conflicted copy 2026-11-29 101500).md",
        "PR 1 CONFLICT.md",
    ] {
        assert!(glob_match("*conflict*", name), "{name}");
    }
    assert!(!glob_match("*conflict*", "PR 1 - Core.md"));
}

// ------------------------------------------------------------------ the mapping

#[test]
fn a_folder_maps_v1_entries_and_new_style_notes_and_a_key_two_notes_name_is_read_from_neither() {
    let n = notes_of(&[
        ("Widget Rollout.md", HUB),
        (
            "PR 1 - Core.md",
            &v1_note("PR 1 - Core", &v1_entry_1("merged"), ""),
        ),
        (
            "PR 2 - Edges.md",
            &new_note("2", "PR 2 - Edges", "repo: widgets\ndepends_on: 1"),
        ),
        ("PR 3 - Docs.md", &new_note("3", "PR 3 - Docs", "")),
        (
            "PR 3 - Docs again.md",
            &new_note("3", "PR 3 - Docs again", ""),
        ),
        ("Context and Decisions.md", &new_note("9", "context", "")),
        ("Notes.md", &fm("title: notes")),
    ]);
    let m = map_folder(Path::new(DIR), &n, &[], &opts());
    assert_eq!(m.plan_id, "wr");
    assert_eq!(m.title, "Widget Rollout");
    assert!(m.tracked);
    assert_eq!(m.v1.items.len(), 1);
    let keys: Vec<&str> = m.items.iter().map(|i| i.key.as_str()).collect();
    assert_eq!(
        keys,
        vec!["2"],
        "the hub, v1's non-notes and a key named twice are no items"
    );
    assert_eq!(
        m.claims.get("1").map(String::as_str),
        Some("PR 1 - Core.md")
    );
    assert!(!m.claims.contains_key("3"));
    assert!(
        m.unmapped
            .iter()
            .any(|u| u.contains("key 3 is named by more than one note")),
        "{:?}",
        m.unmapped
    );
    assert_eq!(
        m.deps.get("PR 2 - Edges.md"),
        Some(&Deps::Keys(vec!["1".into()]))
    );
    // A v1 entry and a new-style note with the same key: neither.
    let n = notes_of(&[
        (
            "PR 1 - Core.md",
            &v1_note("PR 1 - Core", &v1_entry_1("merged"), ""),
        ),
        ("PR 1 - Again.md", &new_note("1", "PR 1 - Again", "")),
    ]);
    let m = map_folder(Path::new(DIR), &n, &[], &opts());
    assert!(m.v1.items.is_empty() && m.items.is_empty());
    assert!(m.v1.sessions.iter().all(|s| s.item.is_none()));
}

#[test]
fn a_folder_with_no_planner_and_no_item_note_is_no_plan() {
    let db = db();
    let inp = input(&[
        ("Widget Rollout.md", &fm("title: Widget Rollout")),
        (
            "PR 1 - Core.md",
            &fm("title: PR 1 - Core\nrepo: widgets\nstatus: merged"),
        ),
    ]);
    assert!(!inp.mapped.tracked);
    let a = db.apply(inp);
    assert_eq!(a.plan, None);
    assert!(db
        .store
        .read(|v| v.plans())
        .wait()
        .unwrap()
        .iter()
        .all(|p| p.id != "wr"));
}

// ------------------------------------------------------------------ applying

#[test]
fn a_new_note_becomes_an_item_and_an_edit_updates_it() {
    let db = db();
    let a = db.apply(input(&[(
        "PR 2 - Edges.md",
        &new_note(
            "2",
            "PR 2 - Edges",
            "repo: widgets\nticket: ACME-2\nkind: research",
        ),
    )]));
    // The plan id is v1's slug of the folder name; the folder is its source.
    assert_eq!(a.plan.as_deref(), Some("wr"));
    assert!(a.plan_created);
    assert_eq!(a.created, vec!["2"]);
    let plan = db.store.read(|v| v.plan("wr")).wait().unwrap().unwrap();
    assert_eq!(plan.title, "Widget Rollout");
    assert_eq!(plan.source_kind, "markdown_dir");
    assert_eq!(plan.source_ref.as_deref(), Some(DIR));
    let i = db.item("wr/2").unwrap();
    assert_eq!(i.state, ItemState::Todo);
    assert_eq!(i.done_rule, DoneRule::ReportAccepted);
    assert_eq!(i.title, "PR 2 - Edges");
    assert_eq!(i.repo.as_deref(), Some("example-org/widgets"));
    assert_eq!(i.ticket.as_deref(), Some("ACME-2"));
    assert_eq!(
        i.note_path.as_deref(),
        Some(format!("{DIR}/PR 2 - Edges.md").as_str())
    );
    // Every event says where it came from.
    let ev = db.events();
    let created = ev.iter().find(|e| e.kind == "item.created").unwrap();
    assert_eq!(created.payload.to_value()["source"], "notes");
    assert_eq!(created.actor_kind, "herdd");
    // The same notes again: nothing changes, nothing is appended.
    let before = db.events().len();
    let a = db.apply(input(&[(
        "PR 2 - Edges.md",
        &new_note(
            "2",
            "PR 2 - Edges",
            "repo: widgets\nticket: ACME-2\nkind: research",
        ),
    )]));
    assert!(a.created.is_empty() && a.changed.is_empty(), "{a:?}");
    assert_eq!(db.events().len(), before);
    // An edit: title, repo and ticket follow; a changed kind does not (a done rule stays).
    let a = db.apply(input(&[(
        "PR 2 - Edges.md",
        &new_note(
            "2",
            "PR 2 - Sharp Edges",
            "repo: other-org/gadgets\nticket: ACME-22\nkind: pr",
        ),
    )]));
    assert_eq!(a.changed, vec!["2"]);
    let i = db.item("wr/2").unwrap();
    assert_eq!(i.title, "PR 2 - Sharp Edges");
    assert_eq!(i.repo.as_deref(), Some("other-org/gadgets"));
    assert_eq!(i.ticket.as_deref(), Some("ACME-22"));
    assert_eq!(i.done_rule, DoneRule::ReportAccepted);
    let changed = db
        .events()
        .into_iter()
        .rfind(|e| e.kind == "item.changed")
        .unwrap();
    let set = &changed.payload.to_value()["set"];
    assert_eq!(set["title"], "PR 2 - Sharp Edges", "{set}");
    // A field the note drops is kept: herd never clears what a worker may have set.
    db.apply(input(&[(
        "PR 2 - Edges.md",
        &new_note("2", "PR 2 - Sharp Edges", ""),
    )]));
    assert_eq!(
        db.item("wr/2").unwrap().repo.as_deref(),
        Some("other-org/gadgets")
    );
}

/// A note is text anyone can write (an agent too), and an item's lane follows its
/// repository: a note that moves an item into a lane leaves it forced Lit, so the note does
/// not put the item under that lane's switch.
#[test]
fn a_note_that_moves_an_item_into_a_lane_leaves_it_forced_lit() {
    let db = db();
    let lanes = || {
        let text = "schema = 0\n[[lane]]\nname = \"gadgets\"\n\
                    match = { repo = \"other-org/gadgets\" }\n\
                    dark = { \"nudge.continue\" = \"auto\" }\nmax_hours = 4\n";
        let mut p = herd_profile::ActiveProfile::defaults("example");
        p.policy = Some(herd_profile::files::parse_policy(text).unwrap());
        p.acked = true;
        crate::lanes::MoveGuard::of(&p)
    };
    let with = |extra: &str| {
        let mut inp = input(&[("PR 2 - Edges.md", &new_note("2", "PR 2 - Edges", extra))]);
        inp.lanes = lanes();
        inp
    };
    // The holds of an item, as (id, who made it, reason).
    let forced = |id: &'static str| -> Vec<(String, String, String)> {
        db.store
            .read(move |v| v.lit_holds(id))
            .wait()
            .unwrap()
            .into_iter()
            .map(|h| (h.id(), h.by_kind.clone(), h.reason))
            .collect()
    };
    let none: Vec<(String, String, String)> = Vec::new();
    // A new item in the lane's repository is in the lane from the start: nothing is forced.
    db.apply(with("repo: other-org/gadgets"));
    db.apply(input(&[(
        "PR 3 - Core.md",
        &new_note("3", "PR 3 - Core", "repo: widgets"),
    )]));
    assert_eq!(forced("wr/2"), none);
    assert_eq!(forced("wr/3"), none);
    // The note of an item outside the lane now names the lane's repository.
    let mut inp = input(&[
        (
            "PR 2 - Edges.md",
            &new_note("2", "PR 2 - Edges", "repo: other-org/gadgets"),
        ),
        (
            "PR 3 - Core.md",
            &new_note("3", "PR 3 - Core", "repo: other-org/gadgets"),
        ),
    ]);
    inp.lanes = lanes();
    let a = db.apply(inp);
    assert_eq!(a.changed, vec!["3"]);
    assert_eq!(
        db.item("wr/3").unwrap().repo.as_deref(),
        Some("other-org/gadgets")
    );
    // The hold is herd's own, made in herdd's name: no caller wrote the note's change.
    assert_eq!(
        forced("wr/3"),
        [(
            "move".to_string(),
            "herdd".to_string(),
            "moved into lane gadgets when its repository changed".to_string()
        )]
    );
    assert_eq!(forced("wr/2"), none);
    let ev = db.events();
    let held = ev
        .iter()
        .rfind(|e| e.kind == "policy.tightened")
        .map(|e| e.payload.to_value())
        .unwrap();
    assert_eq!(held["what"], "lit");
    assert_eq!(held["detail"], "wr/3");
    assert_eq!(
        (&held["hold"], &held["source"]),
        (&json!("move"), &json!("move"))
    );
    assert!(!ev.iter().any(|e| e.kind == "policy.loosened"));
}

#[test]
fn a_removed_note_never_deletes_its_item_and_counts_only_when_seen_twice() {
    let db = db();
    let both = [
        ("PR 1 - Core.md", new_note("1", "PR 1 - Core", "")),
        ("PR 2 - Edges.md", new_note("2", "PR 2 - Edges", "")),
    ];
    let list: Vec<(&str, &str)> = both.iter().map(|(a, b)| (*a, b.as_str())).collect();
    db.apply(input(&list));
    // PR 2's note is removed; PR 1's note no longer names its item.
    let mut inp = input(&[("PR 1 - Core.md", &fm("title: PR 1 - Core"))]);
    let a = db.apply(inp.clone());
    assert!(a.lost.is_empty(), "one look is not enough: {a:?}");
    assert_eq!(a.unconfirmed.iter().collect::<Vec<_>>(), vec!["1", "2"]);
    // The next look still does not see them: confirmed, kept, marked.
    inp.unconfirmed = a.unconfirmed.clone();
    let a = db.apply(inp.clone());
    let lost: Vec<(&str, &str)> = a
        .lost
        .iter()
        .map(|(k, _, w)| (k.as_str(), w.as_str()))
        .collect();
    assert_eq!(lost, vec![("1", "no longer names it"), ("2", "removed")]);
    assert_eq!(
        db.item("wr/2").unwrap().state,
        ItemState::Todo,
        "never deleted"
    );
    assert_eq!(db.extra("wr/2")["note_lost"], "removed");
    assert_eq!(db.extra("wr/1")["note_lost"], "no longer names it");
    // Once marked, a later look says nothing again.
    let a = db.apply(inp);
    assert!(a.lost.is_empty() && a.unconfirmed.is_empty(), "{a:?}");
    // The note comes back: the mark goes.
    db.apply(input(&list));
    assert!(db.extra("wr/2").get("note_lost").is_none());
    assert!(db.extra("wr/1").get("note_lost").is_none());
}

#[test]
fn a_note_seen_once_missing_and_then_back_raises_nothing() {
    let db = db();
    db.apply(input(&[(
        "PR 2 - Edges.md",
        &new_note("2", "PR 2 - Edges", ""),
    )]));
    let a = db.apply(input(&[]));
    assert_eq!(a.unconfirmed.len(), 1);
    let mut back = input(&[("PR 2 - Edges.md", &new_note("2", "PR 2 - Edges", ""))]);
    back.unconfirmed = a.unconfirmed;
    let a = db.apply(back);
    assert!(a.lost.is_empty() && a.unconfirmed.is_empty());
    assert!(db.extra("wr/2").get("note_lost").is_none());
}

#[test]
fn a_note_that_was_not_read_leaves_its_items_alone() {
    let db = db();
    db.apply(input(&[(
        "PR 2 - Edges.md",
        &new_note("2", "PR 2 - Edges", ""),
    )]));
    // The note changed between the two reads: present, not read.
    let mut inp = input(&[]);
    inp.files.insert("PR 2 - Edges.md".into());
    inp.unread.insert("PR 2 - Edges.md".into());
    inp.mapped = map_folder(
        Path::new(DIR),
        &BTreeMap::new(),
        &[("PR 2 - Edges.md".into(), "changed while it was read".into())],
        &opts(),
    );
    let a = db.apply(inp.clone());
    assert!(a.unconfirmed.is_empty() && a.lost.is_empty(), "{a:?}");
    inp.unconfirmed.insert("2".into());
    assert!(db.apply(inp).lost.is_empty());
    assert_eq!(db.item("wr/2").unwrap().title, "PR 2 - Edges");
    // Another note names the same key while the item's own note is not read: the item stays
    // with its note until that note is read again.
    let n = notes_of(&[("PR 2 - Copy.md", &new_note("2", "PR 2 - Copy", ""))]);
    let mut inp = ApplyInput {
        folder: DIR.into(),
        mapped: map_folder(
            Path::new(DIR),
            &n,
            &[("PR 2 - Edges.md".into(), "changed while it was read".into())],
            &opts(),
        ),
        files: ["PR 2 - Edges.md", "PR 2 - Copy.md"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        ..ApplyInput::default()
    };
    inp.unread.insert("PR 2 - Edges.md".into());
    db.apply(inp);
    let i = db.item("wr/2").unwrap();
    assert_eq!(
        (i.title.as_str(), i.note_path.as_deref()),
        (
            "PR 2 - Edges",
            Some(format!("{DIR}/PR 2 - Edges.md").as_str())
        )
    );
}

#[test]
fn v1_entries_arrive_as_the_import_brings_them_and_are_never_overwritten() {
    let db = db();
    let pr1 = |title: &str, status: &str| {
        v1_note(
            title,
            &v1_entry_1(status),
            "# PR 1\n\n## Worker report: PR 1 (2026-01-03)\n\nCore landed.\n",
        )
    };
    let a = db.apply(input(&[
        ("Widget Rollout.md", HUB),
        ("PR 1 - Core.md", &pr1("PR 1 - Core", "merged")),
    ]));
    assert_eq!(a.created, vec!["1"]);
    let i = db.item("wr/1").unwrap();
    assert_eq!(i.state, ItemState::Done);
    assert_eq!(i.done_rule, DoneRule::PrMerged);
    assert_eq!(i.pr_number, Some(11));
    assert_eq!(i.branch.as_deref(), Some("user/acme-1-core"));
    assert_eq!(db.extra("wr/1")["v1_review"], "MERGE");
    assert_eq!(db.extra("wr/1")["depends_on_text"], "none");
    // Its worker and the planner arrive as `lost` rows; its report once.
    let sessions = db
        .store
        .read(|v| v.sessions(&herd_store::model::SessionFilter::default()))
        .wait()
        .unwrap();
    let by_sid = |sid: &str| {
        sessions
            .iter()
            .find(|s| s.harness_session_id.as_deref() == Some(sid))
            .unwrap()
    };
    assert_eq!(by_sid(W1_SID).state.as_str(), "lost");
    assert_eq!(by_sid(W1_SID).item_id.as_deref(), Some("wr/1"));
    assert_eq!(by_sid(PLANNER_SID).role.as_deref(), Some("planner"));
    let reports = db.store.read(|v| v.reports("wr/1")).wait().unwrap();
    assert_eq!(reports.len(), 1);
    // v1 writes a new status and a new report into the note, and the owner retitles it: the
    // state stays herd's, the report comes over once, the title follows.
    let edited = v1_note(
        "PR 1 - Core Widgets",
        &v1_entry_1("todo"),
        "## Worker report: PR 1 (2026-01-03)\n\nCore landed.\n\n## Worker report: PR 1 (2026-01-04)\n\nFollow-up.\n",
    );
    let inp = input(&[("Widget Rollout.md", HUB), ("PR 1 - Core.md", &edited)]);
    db.apply(inp.clone());
    db.apply(inp);
    let i = db.item("wr/1").unwrap();
    assert_eq!(
        i.state,
        ItemState::Done,
        "a note never moves an item's state"
    );
    assert_eq!(i.title, "PR 1 - Core Widgets");
    let reports = db.store.read(|v| v.reports("wr/1")).wait().unwrap();
    assert_eq!(reports.len(), 2, "each report once");
}

#[test]
fn items_made_by_item_add_and_by_the_import_are_the_same_rows() {
    let db = db();
    // `herd item add wr 2` before any note: a plan with no source, an item with no note.
    db.store
        .write(Origin::herdd(), |tx| {
            tx.create_plan(
                NewPlan::new("wr", "Widgets"),
                herd_store::model::EventDraft::new(herd_protocol::EventKind::PlanRegistered),
            )?;
            let mut n = NewItem::new("wr", "2", DoneRule::Manual);
            n.title = "edges".into();
            tx.create_item(n)
        })
        .wait()
        .unwrap();
    // A `plan.import` of the same folder first: the same mapping, through plan.import's own
    // code.
    let n = notes_of(&[
        ("Widget Rollout.md", HUB),
        (
            "PR 1 - Core.md",
            &v1_note("PR 1 - Core", &v1_entry_1("running"), ""),
        ),
    ]);
    let parsed = notes::parse_plan(Path::new(DIR), &n, &[], &opts());
    let mut p = PlanImport {
        plan: parsed.plan.clone().unwrap(),
        items: parsed.items.clone(),
        sessions: parsed.sessions.clone(),
        reports: parsed.reports.clone(),
        unmapped: Vec::new(),
        overwrite: false,
    };
    p.plan.title = "Widgets".into();
    db.store
        .write(Origin::herdd(), move |tx| crate::import::import_new(tx, &p))
        .wait()
        .ok()
        .unwrap();
    // The source reads the folder: it adopts the plan, keeps the imported item, and its note
    // for 2 adopts the item `herd item add` made.
    let a = db.apply(input(&[
        ("Widget Rollout.md", HUB),
        (
            "PR 1 - Core.md",
            &v1_note("PR 1 - Core", &v1_entry_1("running"), ""),
        ),
        (
            "PR 2 - Edges.md",
            &new_note("2", "PR 2 - Edges", "repo: widgets"),
        ),
    ]));
    assert!(a.created.is_empty(), "{a:?}");
    assert_eq!(a.plan.as_deref(), Some("wr"));
    let plan = db.store.read(|v| v.plan("wr")).wait().unwrap().unwrap();
    assert_eq!(plan.source_ref.as_deref(), Some(DIR), "adopted");
    assert_eq!(plan.title, "Widgets", "an adopted plan keeps its title");
    let items = db
        .store
        .read(|v| {
            v.items(&ItemFilter {
                plan: Some("wr".into()),
                states: Vec::new(),
            })
        })
        .wait()
        .unwrap();
    assert_eq!(items.len(), 2);
    let two = db.item("wr/2").unwrap();
    assert_eq!(
        two.note_path.as_deref(),
        Some(format!("{DIR}/PR 2 - Edges.md").as_str())
    );
    assert_eq!(two.title, "PR 2 - Edges");
    assert_eq!(two.done_rule, DoneRule::Manual, "the row item add made");
    assert_eq!(db.item("wr/1").unwrap().state, ItemState::Running);
    // An item whose note lies elsewhere and exists is left to that note.
    db.store
        .write(Origin::herdd(), |tx| {
            let mut n = NewItem::new("wr", "3", DoneRule::Manual);
            n.note_path = Some("/elsewhere/three.md".into());
            tx.create_item(n)
        })
        .wait()
        .unwrap();
    let mut inp = input(&[("PR 3 - Docs.md", &new_note("3", "PR 3 - Docs", ""))]);
    let a = db.apply(inp.clone());
    assert!(
        a.unmapped.iter().any(|u| u.contains("/elsewhere/three.md")),
        "{a:?}"
    );
    assert_eq!(
        db.item("wr/3").unwrap().note_path.as_deref(),
        Some("/elsewhere/three.md")
    );
    // Once that note is gone, this one takes the item.
    inp.exists.insert("/elsewhere/three.md".into(), false);
    db.apply(inp);
    assert_eq!(
        db.item("wr/3").unwrap().note_path.as_deref(),
        Some(format!("{DIR}/PR 3 - Docs.md").as_str())
    );
}

#[test]
fn depends_on_edges_follow_the_note_and_only_the_notes_edges_are_removed() {
    let db = db();
    let run = |two: &str, more: &[(&str, String)]| {
        let mut list: Vec<(String, String)> = vec![
            ("PR 1 - Core.md".into(), new_note("1", "PR 1", "")),
            ("PR 2 - Edges.md".into(), new_note("2", "PR 2", two)),
            ("PR 3 - Docs.md".into(), new_note("3", "PR 3", "")),
        ];
        list.extend(more.iter().map(|(a, b)| (a.to_string(), b.clone())));
        let l: Vec<(&str, &str)> = list.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        db.apply(input(&l))
    };
    let deps = |id: &str| {
        let mut d = db.deps(id);
        d.sort();
        d
    };
    let note = |id: &str| (id.to_string(), Some(NOTE_EDGE.to_string()));
    // An edge to a key made in the same read, and one to a key no item has yet.
    let a = run("depends_on: [1, 9]", &[]);
    assert!(a.pending);
    assert_eq!(deps("wr/2"), vec![note("wr/1")]);
    assert_eq!(db.extra("wr/2")["depends_on_pending"], json!(["9"]));
    // The owner adds 2 -> 3 by hand.
    db.store
        .write(Origin::herdd(), |tx| tx.add_dep("wr/2", "wr/3", None))
        .wait()
        .unwrap();
    // The key the note waits for appears: its edge is made, the wait goes.
    let a = run(
        "depends_on: [1, 9]",
        &[("PR 9 - Last.md", new_note("9", "PR 9", ""))],
    );
    assert!(!a.pending);
    assert_eq!(
        deps("wr/2"),
        vec![note("wr/1"), ("wr/3".into(), None), note("wr/9")]
    );
    assert!(db.extra("wr/2").get("depends_on_pending").is_none());
    // The note drops 9 and 1: herd removes only the edges the note made.
    run(
        "depends_on: 3",
        &[("PR 9 - Last.md", new_note("9", "PR 9", ""))],
    );
    assert_eq!(deps("wr/2"), vec![("wr/3".into(), None)]);
    // Free text: no edge of the note's, the text kept.
    run(
        "depends_on: PR 1 merged first",
        &[("PR 9 - Last.md", new_note("9", "PR 9", ""))],
    );
    assert_eq!(deps("wr/2"), vec![("wr/3".into(), None)]);
    assert_eq!(db.extra("wr/2")["depends_on_text"], "PR 1 merged first");
    // A cycle is refused and said, the rest is kept.
    let a = run(
        "depends_on: 9",
        &[("PR 9 - Last.md", new_note("9", "PR 9", "depends_on: 2"))],
    );
    assert!(
        a.unmapped.iter().any(|u| u.contains("cycle")),
        "{:?}",
        a.unmapped
    );
    assert_eq!(
        deps("wr/9").len() + deps("wr/2").iter().filter(|d| d.0 == "wr/9").count(),
        1
    );
    assert!(db.extra("wr/2").get("depends_on_text").is_none());
    // The note that lost its edge keeps the key, so nothing reads the item as waiting for
    // nothing: herd does not dispatch it, and its status file says why.
    let lost = if deps("wr/9").is_empty() {
        ("wr/9", "2")
    } else {
        ("wr/2", "9")
    };
    assert_eq!(db.extra(lost.0)["depends_on_refused"], json!([lost.1]));
    // The cycle is taken out of the notes: the key goes with it.
    run(
        "depends_on: 3",
        &[("PR 9 - Last.md", new_note("9", "PR 9", "depends_on: 2"))],
    );
    assert!(db.extra("wr/9").get("depends_on_refused").is_none());
    assert!(db.extra("wr/2").get("depends_on_refused").is_none());
}

#[test]
fn a_plan_of_another_folder_that_exists_is_a_conflict_and_a_gone_one_is_taken_over() {
    let db = db();
    db.apply(input(&[("PR 1 - Core.md", &new_note("1", "PR 1", ""))]));
    // Another folder whose hub gives the same plan id.
    let other = "/notes/plans/Wider Roads";
    let hub = fm("title: Wider Roads\nslug: wr");
    let n = notes_of(&[
        ("Wider Roads.md", &hub),
        ("PR 5 - Lanes.md", &new_note("5", "PR 5", "")),
    ]);
    let mut inp = ApplyInput {
        folder: other.into(),
        mapped: map_folder(Path::new(other), &n, &[], &opts()),
        files: n.keys().cloned().collect(),
        ..ApplyInput::default()
    };
    let a = db.apply(inp.clone());
    assert!(a.conflict.as_deref().unwrap_or("").contains("wr"), "{a:?}");
    assert!(db.item("wr/5").is_none(), "nothing written");
    // The first folder is gone (renamed): the new one takes the plan over; the old notes count
    // as removed once seen twice.
    inp.exists.insert(DIR.into(), false);
    inp.exists.insert(format!("{DIR}/PR 1 - Core.md"), false);
    let a = db.apply(inp.clone());
    assert_eq!(a.plan.as_deref(), Some("wr"));
    assert_eq!(a.created, vec!["5"]);
    let plan = db.store.read(|v| v.plan("wr")).wait().unwrap().unwrap();
    assert_eq!(plan.source_ref.as_deref(), Some(other));
    assert_eq!(plan.title, "Wider Roads");
    inp.unconfirmed = a.unconfirmed;
    let a = db.apply(inp);
    assert_eq!(a.lost.len(), 1, "{a:?}");
    assert_eq!(db.extra("wr/1")["note_lost"], "removed");
}

#[test]
fn a_gone_plan_folder_keeps_its_items() {
    let db = db();
    db.apply(input(&[("PR 1 - Core.md", &new_note("1", "PR 1", ""))]));
    let mut gone = ApplyInput {
        folder: DIR.into(),
        gone: true,
        ..ApplyInput::default()
    };
    let a = db.apply(gone.clone());
    assert_eq!(a.plan.as_deref(), Some("wr"));
    gone.unconfirmed = a.unconfirmed;
    let a = db.apply(gone);
    assert_eq!(a.lost.len(), 1);
    assert_eq!(db.item("wr/1").unwrap().state, ItemState::Todo);
}

// ------------------------------------------------------------------ status file

fn scratch() -> (TempDir, PathBuf) {
    let d = herd_testkit::test_dir();
    let p = d.path().canonicalize().unwrap();
    (Box::new(d), p)
}

type TempDir = Box<dyn std::any::Any>;

#[test]
fn the_status_file_stays_inside_the_plan_folder() {
    let folder = Path::new("/notes/plans/Widget Rollout");
    let gen = Path::new("/home/state/generated/plans");
    assert_eq!(
        status::target("_status.md", folder, "wr", gen).unwrap(),
        folder.join("_status.md")
    );
    assert_eq!(
        status::target("{plan} status.md", folder, "wr", gen).unwrap(),
        folder.join("Widget Rollout status.md")
    );
    assert_eq!(
        status::target("", folder, "wr", gen).unwrap(),
        gen.join("wr.md")
    );
    for bad in ["../_status.md", "/tmp/_status.md", "a/../../b.md", "./x.md"] {
        assert!(status::target(bad, folder, "wr", gen).is_err(), "{bad}");
    }
}

#[test]
fn the_status_file_is_written_only_under_a_write_root_and_only_over_herds_own_file() {
    let (_d, root) = scratch();
    let notes = root.join("notes");
    let plan = notes.join("Widget Rollout");
    let outside = root.join("outside");
    std::fs::create_dir_all(&plan).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let hdr = status::header("7f3a9c21", "example");
    let text = format!("{hdr}\n\n# Widget Rollout: status\n");
    let roots = vec![notes.clone()];
    // Outside every write root: refused, nothing written.
    let why = status::put(&outside.join("_status.md"), &text, &roots, &hdr, ".t1").unwrap_err();
    assert!(why.contains("not under a write root"), "{why}");
    assert!(!outside.join("_status.md").exists());
    // A link inside the root that leads out is resolved first.
    std::os::unix::fs::symlink(&outside, notes.join("link")).unwrap();
    assert!(status::put(&notes.join("link/_status.md"), &text, &roots, &hdr, ".t2").is_err());
    assert!(!outside.join("_status.md").exists());
    // A new file is written; the same text again writes nothing.
    let target = plan.join("_status.md");
    assert_eq!(
        status::put(&target, &text, &roots, &hdr, ".t3"),
        Ok(Put::Wrote)
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), text);
    assert_eq!(
        status::put(&target, &text, &roots, &hdr, ".t4"),
        Ok(Put::Same)
    );
    let text2 = format!("{text}\nmore\n");
    assert_eq!(
        status::put(&target, &text2, &roots, &hdr, ".t5"),
        Ok(Put::Wrote)
    );
    // A file the owner wrote, another machine's file, and a link are never overwritten.
    std::fs::write(&target, "# my notes\n").unwrap();
    let why = status::put(&target, &text, &roots, &hdr, ".t6").unwrap_err();
    assert!(why.contains("herd did not write it"), "{why}");
    let other = status::header("0b0b0b0b", "example");
    std::fs::write(&target, format!("{other}\n")).unwrap();
    let why = status::put(&target, &text, &roots, &hdr, ".t7").unwrap_err();
    assert!(why.contains("another herd"), "{why}");
    std::fs::remove_file(&target).unwrap();
    std::os::unix::fs::symlink(outside.join("victim.md"), &target).unwrap();
    let why = status::put(&target, &text, &roots, &hdr, ".t8").unwrap_err();
    assert!(why.contains("symbolic link"), "{why}");
    assert!(!outside.join("victim.md").exists());
    // A folder that is gone: nothing to do.
    assert_eq!(
        status::put(&notes.join("Gone/_status.md"), &text, &roots, &hdr, ".t9"),
        Ok(Put::NoFolder)
    );
    // No temporary file is left behind.
    let left: Vec<_> = std::fs::read_dir(&plan)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with('.'))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn the_status_file_is_replaced_whole_or_not_at_all() {
    let (_d, root) = scratch();
    let target = root.join("_status.md");
    std::fs::write(&target, "old whole text\n").unwrap();
    let before = std::fs::metadata(&target).unwrap().ino();
    let mut reader = std::fs::File::open(&target).unwrap();
    // The temporary name is taken (here by a folder): the write fails, the file is as it was.
    let tmp = root.join(".x.tmp");
    std::fs::create_dir(&tmp).unwrap();
    assert!(status::write_atomic(&target, b"new text\n", &tmp).is_err());
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "old whole text\n"
    );
    assert!(tmp.is_dir(), "a path herd did not create is not removed");
    std::fs::remove_dir(&tmp).unwrap();
    // It succeeds by rename: a new file in place, a reader of the old one still reads it whole.
    status::write_atomic(&target, b"new text\n", &tmp).unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "new text\n");
    assert_ne!(std::fs::metadata(&target).unwrap().ino(), before);
    let mut old = String::new();
    std::io::Read::read_to_string(&mut reader, &mut old).unwrap();
    assert_eq!(old, "old whole text\n");
    assert!(!tmp.exists());
}

#[test]
fn the_status_file_shows_items_states_sessions_verdicts_dependencies_and_reports() {
    let db = db();
    db.apply(input(&[
        ("Widget Rollout.md", HUB),
        (
            "PR 1 - Core.md",
            &v1_note(
                "PR 1 - Core",
                &v1_entry_1("ready"),
                "## Worker report: PR 1 (2026-01-03)\n\nCore landed.\n\n### A heading inside | a pipe\n",
            ),
        ),
        ("PR 2 - Edges.md", &new_note("2", "PR 2 | Edges", "depends_on: [1, 7]")),
        ("PR 10 - Late.md", &new_note("10", "PR 10", "depends_on: after the launch")),
    ]));
    let mut st = db
        .store
        .read(|v| {
            let plan = v.plan("wr")?.unwrap();
            status::collect(v, plan)
        })
        .wait()
        .unwrap();
    // A counted verdict (the store counts one only against a forge fact, which this test has
    // not): shown with its commit.
    st.items[0].item.verdict = Some(Verdict::Merge);
    st.items[0].item.verdict_sha = Some("9f2c1ab0d".into());
    let hdr = status::header("7f3a9c21", "example");
    let text = status::render(
        &st,
        &hdr,
        &["\"x.md\": id \"a b\" is not an item key".into()],
    );
    assert!(text.starts_with(&format!("{hdr}\n")), "{text}");
    assert!(text.contains("# Widget Rollout: status"), "{text}");
    assert!(
        text.contains("Plan `wr`, 3 items: 2 todo, 1 ready."),
        "{text}"
    );
    assert!(text.contains("Planner: wr-planner, lost."), "{text}");
    assert!(
        text.contains("| [[PR 1 - Core\\|1]] | PR 1 - Core | ready | example-org/widgets | #11 | wr-pr1, lost | merge at 9f2c1ab |"),
        "{text}"
    );
    assert!(
        text.contains("| PR 2 \\| Edges |"),
        "a pipe in a title is escaped: {text}"
    );
    // Natural order: 1, 2, 10.
    let (a, b, c) = (
        text.find("[[PR 1 - Core").unwrap(),
        text.find("[[PR 2 - Edges").unwrap(),
        text.find("[[PR 10 - Late").unwrap(),
    );
    assert!(a < b && b < c, "{text}");
    assert!(text.contains("- 2 after 1 (ready)"), "{text}");
    assert!(
        text.contains("- 2 waits for 7: no item has that key yet"),
        "{text}"
    );
    assert!(
        text.contains(
            "- 10: \"after the launch\" (as written; herd does not read it, and never starts \
             this item by itself)"
        ),
        "{text}"
    );
    assert!(!text.contains("\"none\""), "`none` is not shown: {text}");
    assert!(text.contains("## Needs a look\n\n- \"x.md\": id"), "{text}");
    assert!(
        text.contains("### 1: PR 1 - Core, 2026-01-03 00:00 UTC"),
        "{text}"
    );
    assert!(
        text.contains("> Core landed.\n>\n> ### A heading inside | a pipe\n"),
        "{text}"
    );
    // Without a counted verdict, v1's review word.
    st.items[0].item.verdict = None;
    let text2 = status::render(&st, &hdr, &[]);
    assert!(text2.contains("| wr-pr1, lost | note: MERGE |"), "{text2}");
    // The same rows render the same text.
    assert_eq!(text2, status::render(&st, &hdr, &[]));
}

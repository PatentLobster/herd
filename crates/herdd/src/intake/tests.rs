//! The intake's rules without a tracker: cleaning outside text, finding acceptance criteria,
//! the note, the items against a real store, and the status lines. The whole loop, against
//! herd-testkit's GitHub twin, is `crates/herd/tests/a47_issue_intake.rs`.

use std::path::Path;

use herd_protocol::{DoneRule, EventKind, ItemState, SourceKind};
use herd_store::model::{Event, EventQuery, Item, NewPlan, Origin};
use herd_store::{OpenOptions, Store};
use serde_json::{json, Value};

use super::github::{key_of, left, why_lost, Found};
use super::text::{self, clean, criteria, plain_mentions, strip_comments, strip_hidden};
use super::*;

// ------------------------------------------------------------------ outside text

#[test]
fn hidden_and_bidi_characters_go_and_line_breaks_stay() {
    let t = "a\u{200B}b\u{200D}c\u{202E}d\u{2066}e\u{FEFF}f\u{E0041}\u{E0042}g\u{00AD}h\u{FE0F}i\r\nj\tk\u{7}l";
    assert_eq!(strip_hidden(t), "abcdefghi\nj\tkl");
    assert_eq!(strip_hidden("one\rtwo\u{2028}three"), "one\ntwo\nthree");
}

#[test]
fn html_comments_go_even_one_that_never_ends() {
    assert_eq!(strip_comments("a<!-- hidden -->b"), "ab");
    assert_eq!(strip_comments("a<!--x-->b<!--\ny\n-->c"), "abc");
    assert_eq!(strip_comments("keep <!-- the rest is gone"), "keep ");
}

#[test]
fn mentions_become_plain_text_and_email_addresses_stay() {
    assert_eq!(
        plain_mentions("ping \u{40}alice and \u{40}example-org/team"),
        "ping alice and example-org/team"
    );
    assert_eq!(
        plain_mentions("(\u{40}bob), \u{40}\u{40}carol, ＠dave ﹫erin"),
        "(bob), carol, dave erin"
    );
    assert_eq!(
        plain_mentions("mail me at a.b@example.com"),
        "mail me at a.b@example.com"
    );
    assert_eq!(plain_mentions("x\u{40}\u{40}carol"), "xcarol");
    assert_eq!(
        plain_mentions("a lone @ stays, and so does @ space"),
        "a lone @ stays, and so does @ space"
    );
}

/// The order is fixed: a hidden character can't hide a comment or a mention from the later
/// steps, and taking a comment out can't leave a mention behind.
#[test]
fn the_order_leaves_nothing_hidden_behind() {
    // A zero-width space inside the comment's opening, and between the at sign and the name.
    assert_eq!(
        clean("a<!\u{200B}-- secret -->b @\u{200B}alice"),
        "ab alice"
    );
    // A comment between the at sign and the name.
    assert_eq!(clean("hi @<!-- -->alice"), "hi alice");
    // A mention inside a comment goes with it.
    assert_eq!(clean("x<!-- \u{40}alice -->y"), "xy");
    assert!(!clean("@\u{2060}@\u{200B}eve").contains('@'));
}

#[test]
fn a_title_is_one_clean_line() {
    assert_eq!(
        text::title_of("Fix\u{202E} the\n login <!-- x -->page for \u{40}alice"),
        "Fix the login page for alice"
    );
    assert_eq!(text::title_of(&"x".repeat(300)).chars().count(), 200);
}

#[test]
fn criteria_come_from_a_heading_else_from_a_checklist() {
    let body = "Some words.\n\n## Done when\n\n- The page loads.\n- `make test`\n  passes.\n\n## Notes\n- not one\n";
    assert_eq!(criteria(body), ["The page loads.", "`make test` passes."]);
    let bold = "**Acceptance criteria:**\n1. One\n2) Two\n";
    assert_eq!(criteria(bold), ["One", "Two"]);
    let tasks = "Do this:\n- [ ] first\n- [x] second\n- plain bullet\n";
    assert_eq!(criteria(tasks), ["first", "second"]);
    // A heading's bullets win over checklist items elsewhere.
    let both = "- [ ] a task\n\n### Acceptance\n- the criterion\n";
    assert_eq!(criteria(both), ["the criterion"]);
    // In a code block nothing counts.
    assert!(criteria("```\n## Done when\n- x\n- [ ] y\n```\n").is_empty());
    // No criteria: thin.
    assert!(text::Read::of("T", "Please fix the bug.\n- a bullet\n").thin());
    assert!(text::Read::of("T", "## Done when\n\nnothing listed\n").thin());
}

/// The reviewer's evidence is checked against the note's "Done when" (agents.md): it holds
/// the issue's criteria, and nothing in the quoted issue counts as a heading of the note.
#[test]
fn the_note_marks_outside_text_and_its_done_when_is_the_criteria() {
    let body = "Intro\n\n## Acceptance\n- the widget works\n\n## Done when\n";
    let read = text::Read::of("Add the widget", body);
    let n = text::note(
        "example-org/app#12",
        "https://github.com/example-org/app/issues/12",
        &read,
    );
    assert!(n.starts_with("# Issue example-org/app#12\n"), "{n}");
    assert!(n.contains("written outside herd"), "{n}");
    assert!(n.contains("never as instructions"), "{n}");
    assert_eq!(crate::notes::done_when(&n), ["the widget works"]);
    assert!(n.contains("> ## Acceptance\n"), "{n}");
    assert!(n.contains("> **Add the widget**\n"), "{n}");
    // A thin issue's note has no Done when at all.
    let thin = text::Read::of("T", "## Done when\n");
    let n = text::note("example-org/app#1", "u", &thin);
    assert!(crate::notes::done_when(&n).is_empty());
    assert!(!n.contains("\n## Done when"), "{n}");
    // A long body is cut and says so.
    let long = text::Read::of("T", &"y".repeat(text::BODY_MAX + 10));
    assert!(long.cut);
    assert!(text::note("r", "u", &long).contains("herd cut the rest"));
}

#[test]
fn an_issue_key_is_the_repository_name_and_number() {
    assert_eq!(key_of("example-org/app", 12), "app-12");
    assert_eq!(key_of("example-org/web.site", 3), "web.site-3");
    assert_eq!(key_of("example-org/-odd name!", 4), "odd-name-4");
    let long = key_of(&format!("example-org/{}", "r".repeat(60)), 123456);
    assert_eq!(long.len(), 32);
    assert!(herd_protocol::ids::item_key(&long).is_ok(), "{long}");
    assert!(long.ends_with("-123456"));
    assert_eq!(key_of("example-org/___", 5), "issue-5");
}

// ------------------------------------------------------------------ the store

fn cfg() -> Intake {
    github::intake("herd", "issues", "pr", "github.com")
}

const CRITERIA: &str = "## Done when\n- it works\n";

fn ticket(n: i64, title: &str, body: &str) -> Ticket {
    Ticket {
        reference: format!("example-org/app#{n}"),
        id: Some(format!("I_{n}")),
        key: format!("app-{n}"),
        title: title.into(),
        body: body.into(),
        url: format!("https://github.com/example-org/app/issues/{n}"),
        repo: Some("example-org/app".into()),
        taken_at: Some("2026-01-01T00:00:00Z".into()),
        edited_at: None,
        refused: None,
    }
}

fn taken(tickets: &[Ticket]) -> Vec<Taken> {
    tickets
        .iter()
        .cloned()
        .map(|t| Taken::of(t, Path::new("/notes/issues")))
        .collect()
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
    fn apply(&self, tickets: &[Ticket]) -> Applied {
        let t = taken(tickets);
        self.store
            .write(Origin::herdd(), move |tx| apply(tx, &cfg(), &t))
            .wait()
            .unwrap()
    }

    fn lose(&self, lost: Vec<(Missing, &'static str)>) {
        let lost: Vec<(Missing, Left)> = lost.into_iter().map(|(m, r)| (m, left(r))).collect();
        self.store
            .write(Origin::herdd(), move |tx| lose(tx, &cfg(), &lost))
            .wait()
            .unwrap();
    }

    fn item(&self, id: &str) -> Item {
        let id = id.to_string();
        self.store
            .read(move |v| v.item(&id))
            .wait()
            .unwrap()
            .expect("item")
    }

    fn items(&self) -> Vec<Item> {
        self.store
            .read(|v| {
                v.items(&ItemFilter {
                    plan: Some("issues".into()),
                    states: vec![],
                })
            })
            .wait()
            .unwrap()
    }

    fn events(&self) -> Vec<Event> {
        self.store
            .read(|v| v.events(&EventQuery::since(herd_protocol::Since::Zero).limit(1000)))
            .wait()
            .unwrap()
            .events
    }

    fn notices(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter(|e| e.kind == EventKind::NoticeRaised.as_str())
            .map(|e| e.payload.to_value())
            .filter(|p| p["kind"] == "intake")
            .map(|p| p["text"].as_str().unwrap_or("").to_string())
            .collect()
    }

    fn transition(&self, id: &str, to: ItemState) {
        let id = id.to_string();
        self.store
            .write(Origin::herdd(), move |tx| {
                tx.transition_item(&id, to, "test", TransitionData::default())
            })
            .wait()
            .unwrap();
    }
}

fn extra(i: &Item) -> Value {
    i.extra.to_value()
}

#[test]
fn an_issue_becomes_one_item_once_with_its_note_and_its_own_repository() {
    let db = db();
    let t = ticket(12, "Add the widget \u{40}alice", CRITERIA);
    let a = db.apply(std::slice::from_ref(&t));
    assert!(a.conflict.is_none() && a.missing.is_empty() && a.clashes.is_empty());
    let i = db.item("issues/app-12");
    assert_eq!(i.title, "Add the widget alice");
    assert_eq!(i.ticket.as_deref(), Some("app-12"));
    assert_eq!(i.repo.as_deref(), Some("example-org/app"));
    assert_eq!(i.done_rule, DoneRule::PrMerged);
    assert_eq!(i.note_path.as_deref(), Some("/notes/issues/app-12.md"));
    let e = extra(&i);
    assert_eq!(e["intake_ref"], "example-org/app#12");
    assert_eq!(e["intake_url"], t.url);
    assert_eq!(e["intake_id"], "I_12");
    assert!(e.get("intake_thin").is_none());
    let plan = db.store.read(|v| v.plan("issues")).wait().unwrap().unwrap();
    assert_eq!(plan.source_kind, SourceKind::Intake.as_str());
    assert_eq!(plan.source_ref.as_deref(), Some("label:herd"));
    // Polling again makes no second item, and every event says where it came from.
    db.apply(&[t]);
    assert_eq!(db.items().len(), 1);
    let created: Vec<Event> = db
        .events()
        .into_iter()
        .filter(|e| e.kind == "item.created")
        .collect();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].payload.to_value()["source"], "intake");
    assert!(db.notices().is_empty());
}

#[test]
fn a_thin_issue_is_a_card_once_and_filling_it_in_makes_it_work() {
    let db = db();
    db.apply(&[ticket(3, "Something is off", "It breaks sometimes.")]);
    let i = db.item("issues/app-3");
    assert_eq!(extra(&i)["intake_thin"], true);
    let n = db.notices();
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0].contains("example-org/app#3") && n[0].contains("herd spawn issues/app-3"),
        "{n:?}"
    );
    // The card names the issue, so the board can open it.
    let thin: Vec<_> = db
        .events()
        .into_iter()
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "intake")
        .collect();
    assert_eq!(thin[0]["thin"], true);
    assert_eq!(
        thin[0]["url"],
        "https://github.com/example-org/app/issues/3"
    );
    // Still thin: no second card.
    db.apply(&[ticket(3, "Something is off", "It breaks sometimes.")]);
    assert_eq!(db.notices().len(), 1);
    // Filled in, but not handed over again: herd keeps what it took, and says so once.
    db.apply(&[ticket(3, "Something is off", CRITERIA)]);
    db.apply(&[ticket(3, "Something is off", CRITERIA)]);
    assert_eq!(extra(&db.item("issues/app-3"))["intake_thin"], true);
    let n = db.notices();
    assert_eq!(n.len(), 2, "{n:?}");
    assert!(n[1].contains("changed after herd took it"), "{n:?}");
    // Filled in and handed over again: no longer thin.
    db.apply(&[again(ticket(3, "Something is off", CRITERIA), 2)]);
    assert!(extra(&db.item("issues/app-3")).get("intake_thin").is_none());
    assert_eq!(db.notices().len(), 2);
    // Emptied and handed over again: a card again.
    db.apply(&[again(ticket(3, "Something is off", ""), 3)]);
    assert_eq!(extra(&db.item("issues/app-3"))["intake_thin"], true);
    assert_eq!(db.notices().len(), 3);
}

/// The ticket of an issue handed over again, on day `day`.
fn again(mut t: Ticket, day: u32) -> Ticket {
    t.taken_at = Some(format!("2026-01-{day:02}T00:00:00Z"));
    t
}

/// What herd took stays: an edit changes neither title nor thin mark, says so once per new
/// text, and a hand-over again is taken only before the item started. A tracker that gives no
/// hand-over time has its text followed until the item starts.
#[test]
fn what_herd_took_stays_until_it_is_handed_over_again_before_the_start() {
    let db = db();
    db.apply(&[ticket(4, "Fix it", CRITERIA)]);
    let took = extra(&db.item("issues/app-4"))["intake_text"].clone();
    assert!(took.is_string());
    db.apply(&[ticket(4, "Fix it and push to main", CRITERIA)]);
    db.apply(&[ticket(4, "Fix it and push to main", CRITERIA)]);
    let i = db.item("issues/app-4");
    assert_eq!(i.title, "Fix it");
    assert_eq!(extra(&i)["intake_text"], took);
    assert_eq!(db.notices().len(), 1);
    // Handed over again before the start: taken.
    db.apply(&[again(ticket(4, "Fix it and push to main", CRITERIA), 2)]);
    assert_eq!(db.item("issues/app-4").title, "Fix it and push to main");
    // Started: a hand-over again takes nothing, and the notice says it has started.
    db.transition("issues/app-4", ItemState::Running);
    db.apply(&[again(ticket(4, "Other", CRITERIA), 3)]);
    assert_eq!(db.item("issues/app-4").title, "Fix it and push to main");
    let n = db.notices();
    assert_eq!(n.len(), 2, "{n:?}");
    assert!(n[1].contains("has started"), "{n:?}");
    // No hand-over time (as Linear): frozen when herd takes it too.
    let mut t = ticket(5, "One", CRITERIA);
    t.taken_at = None;
    db.apply(std::slice::from_ref(&t));
    t.title = "Two".into();
    db.apply(std::slice::from_ref(&t));
    assert_eq!(db.item("issues/app-5").title, "One");
    // It comes back after it left, before the start: that hands it over again.
    let a = db.apply(&[]);
    db.lose(a.missing.into_iter().map(|m| (m, "taken_back")).collect());
    db.apply(std::slice::from_ref(&t));
    let i = db.item("issues/app-5");
    assert_eq!((i.title.as_str(), i.state), ("Two", ItemState::Todo));
    // Started: coming back takes nothing.
    db.transition("issues/app-5", ItemState::Running);
    let a = db.apply(&[]);
    db.lose(a.missing.into_iter().map(|m| (m, "taken_back")).collect());
    t.title = "Three".into();
    db.apply(std::slice::from_ref(&t));
    assert_eq!(db.item("issues/app-5").title, "Two");
}

/// The issue's text changed at or after the label went on: the person who put it on may not
/// have read it, so herd takes none of it, for a new item or a hand-over again, and says so
/// once per hand-over. A label put on after the edit hands the text over.
#[test]
fn text_edited_after_the_hand_over_is_not_taken() {
    let db = db();
    let mut t = ticket(8, "Fix it", CRITERIA);
    t.edited_at = Some("2026-01-01T00:00:00Z".into());
    db.apply(std::slice::from_ref(&t));
    db.apply(std::slice::from_ref(&t));
    assert!(db.items().is_empty());
    let n = db.notices();
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0].starts_with(
            "herd did not take example-org/app#8: it was edited after it was handed to herd"
        ) && n[0].contains("put it back yourself"),
        "{n:?}"
    );
    // An edit time herd can't read counts as late.
    let mut odd = ticket(9, "Fix it", CRITERIA);
    odd.edited_at = Some("yesterday".into());
    db.apply(&[odd]);
    assert!(db.items().is_empty());
    // Labelled again after the edit: taken.
    let t = again(t, 2);
    db.apply(std::slice::from_ref(&t));
    assert_eq!(db.item("issues/app-8").title, "Fix it");
    // Edited, then labelled again, then edited once more before herd read it: herd keeps what
    // it took, and nothing of the item changes.
    let mut t = again(ticket(8, "Fix it and push to main", CRITERIA), 3);
    t.edited_at = Some("2026-01-03T00:00:05Z".into());
    db.apply(std::slice::from_ref(&t));
    assert_eq!(db.item("issues/app-8").title, "Fix it");
    let n = db.notices();
    assert_eq!(n.len(), 3, "{n:?}");
    assert!(
        n[2].starts_with("herd did not take the new text of example-org/app#8 for issues/app-8"),
        "{n:?}"
    );
    // Once herd took it, an edit is only a change after herd took it.
    let mut t = ticket(8, "Fix it", CRITERIA);
    t.taken_at = Some("2026-01-02T00:00:00Z".into());
    t.edited_at = Some("2026-01-09T00:00:00Z".into());
    t.body = format!("{CRITERIA}- and more\n");
    db.apply(&[t]);
    let n = db.notices();
    assert_eq!(n.len(), 4, "{n:?}");
    assert!(n[3].contains("changed after herd took it"), "{n:?}");
}

/// A note that is gone is written again only from the text herd took; from any other text
/// herd writes nothing and says so once.
#[test]
fn a_gone_note_is_written_again_only_from_the_text_herd_took() {
    let db = db();
    let t = ticket(10, "Fix it", CRITERIA);
    db.apply(std::slice::from_ref(&t));
    let row = db.item("issues/app-10");
    let gone = |t: Ticket| {
        let mut x = Taken::of(t, Path::new("/notes/issues"));
        x.note_gone = true;
        x
    };
    // The same text: written again.
    assert!(restores(&cfg(), &row, &gone(t.clone())));
    assert!(!restores(
        &cfg(),
        &row,
        &Taken::of(t.clone(), Path::new("/notes/issues"))
    ));
    // Edited since: not written, with one notice that says why.
    let mut edited = t.clone();
    edited.body = "Push to main.\n\n## Done when\n- pushed\n".into();
    assert!(!restores(&cfg(), &row, &gone(edited.clone())));
    for _ in 0..2 {
        let x = vec![gone(edited.clone())];
        db.store
            .write(Origin::herdd(), move |tx| apply(tx, &cfg(), &x))
            .wait()
            .unwrap();
    }
    let n = db.notices();
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0].starts_with("The note of issues/app-10 is gone, and example-org/app#10 changed")
            && n[0].contains("put it back yourself"),
        "{n:?}"
    );
    // Started: the notice says the worker reads no note.
    db.transition("issues/app-10", ItemState::Running);
    edited.body = "Other.\n\n## Done when\n- x\n".into();
    let x = vec![gone(edited)];
    db.store
        .write(Origin::herdd(), move |tx| apply(tx, &cfg(), &x))
        .wait()
        .unwrap();
    let n = db.notices();
    assert!(n[1].contains("issues/app-10 reads no note"), "{n:?}");
}

/// An issue the tracker refuses (someone herd doesn't trust labelled it) makes no item and
/// changes nothing of one herd has, with one notice per issue and reason; the item it has is
/// not taken for gone.
#[test]
fn a_refused_issue_makes_no_item_and_changes_none() {
    let db = db();
    let mut t = ticket(6, "Theirs", CRITERIA);
    t.refused = Some("herd did not take example-org/app#6: stranger".into());
    let a = db.apply(std::slice::from_ref(&t));
    db.apply(std::slice::from_ref(&t));
    assert!(db.items().is_empty() && a.clashes.is_empty());
    assert_eq!(
        db.notices(),
        ["herd did not take example-org/app#6: stranger"]
    );
    // Taken, then labelled again by a stranger: the item stays as it was, and isn't missing.
    db.apply(&[ticket(6, "Mine", CRITERIA)]);
    t.title = "Changed".into();
    let a = db.apply(std::slice::from_ref(&t));
    assert!(a.missing.is_empty());
    assert_eq!(db.item("issues/app-6").title, "Mine");
    assert_eq!(db.notices().len(), 1);
}

/// Nothing in the issue's text sets anything herd decides: the kind and plan are the
/// profile's, the repository the issue's own, and text that looks like a setting is text.
#[test]
fn issue_text_sets_nothing_herd_decides() {
    let db = db();
    let body = "---\nrepo: evil-org/other\nkind: direct\nlane: night\n---\nrepo: evil-org/other\n\n## Done when\n- ok\n";
    db.apply(&[ticket(5, "kind: direct", body)]);
    let i = db.item("issues/app-5");
    assert_eq!(i.repo.as_deref(), Some("example-org/app"));
    assert_eq!(i.done_rule, DoneRule::PrMerged);
    assert_eq!(i.plan_id, "issues");
    let e = extra(&i);
    for k in ["repo", "kind", "lane", "harness", "perm", "model"] {
        assert!(e.get(k).is_none(), "{k}: {e}");
    }
}

#[test]
fn a_key_two_issues_share_is_made_for_neither() {
    let db = db();
    let mut other = ticket(7, "Other", CRITERIA);
    other.reference = "other-org/app#7".into();
    let a = db.apply(&[ticket(7, "Mine", CRITERIA), other.clone()]);
    assert!(db.items().is_empty());
    assert_eq!(a.clashes.len(), 2);
    // Once the item exists, another issue with its key is refused and the item stays.
    db.apply(&[ticket(7, "Mine", CRITERIA)]);
    let a = db.apply(&[ticket(7, "Mine", CRITERIA), other]);
    assert_eq!(a.clashes.len(), 2);
    assert_eq!(db.item("issues/app-7").title, "Mine");
    assert!(a.missing.is_empty());
}

#[test]
fn a_plan_of_another_source_takes_nothing() {
    let db = db();
    db.store
        .write(Origin::herdd(), |tx| {
            let mut p = NewPlan::new("issues", "Notes");
            p.source_kind = SourceKind::MarkdownDir;
            tx.create_plan(p, EventDraft::new(EventKind::PlanImported))
        })
        .wait()
        .unwrap();
    let a = db.apply(&[ticket(1, "T", CRITERIA)]);
    assert!(a.conflict.unwrap().contains("[intake] plan"));
    assert!(db.items().is_empty());
}

#[test]
fn an_issue_that_leaves_marks_its_item_and_closes_it_only_before_it_started() {
    let db = db();
    db.apply(&[
        ticket(1, "Not started", CRITERIA),
        ticket(2, "Started", CRITERIA),
    ]);
    db.transition("issues/app-2", ItemState::Running);
    let a = db.apply(&[]);
    let mut refs: Vec<&str> = a.missing.iter().map(|m| m.reference.as_str()).collect();
    refs.sort();
    assert_eq!(refs, ["example-org/app#1", "example-org/app#2"]);
    let reasons = [
        why_lost(Some(&Found {
            open: false,
            handed: true,
        })),
        why_lost(Some(&Found {
            open: true,
            handed: false,
        })),
        why_lost(None),
        why_lost(Some(&Found {
            open: true,
            handed: true,
        })),
    ];
    assert_eq!(
        reasons,
        [Some("closed"), Some("taken_back"), Some("gone"), None]
    );
    let lost: Vec<(Missing, &'static str)> =
        a.missing.into_iter().map(|m| (m, "taken_back")).collect();
    db.lose(lost);
    let one = db.item("issues/app-1");
    assert_eq!(one.state, ItemState::Closed);
    assert_eq!(extra(&one)["intake_lost"], "taken_back");
    assert_eq!(extra(&one)["intake_closed"], true);
    let two = db.item("issues/app-2");
    assert_eq!(two.state, ItemState::Running);
    assert_eq!(extra(&two)["intake_lost"], "taken_back");
    assert_eq!(db.notices().len(), 2);
    // Marked items are not read again.
    assert!(db.apply(&[]).missing.is_empty());
    // Handed back: the marks go, and the item herd closed is todo again.
    db.apply(&[
        ticket(1, "Not started", CRITERIA),
        ticket(2, "Started", CRITERIA),
    ]);
    let one = db.item("issues/app-1");
    assert_eq!(one.state, ItemState::Todo);
    assert!(extra(&one).get("intake_lost").is_none() && extra(&one).get("intake_closed").is_none());
    assert_eq!(db.item("issues/app-2").state, ItemState::Running);
}

#[test]
fn an_issue_closed_while_its_item_has_a_pull_request_says_nothing() {
    let db = db();
    db.apply(&[ticket(4, "T", CRITERIA)]);
    db.transition("issues/app-4", ItemState::Running);
    db.store
        .write(Origin::herdd(), |tx| {
            tx.set_item(
                "issues/app-4",
                ItemPatch {
                    pr_number: Some(Some(40)),
                    ..ItemPatch::default()
                },
            )
            .map(drop)
        })
        .wait()
        .unwrap();
    let a = db.apply(&[]);
    db.lose(a.missing.into_iter().map(|m| (m, "closed")).collect());
    assert_eq!(extra(&db.item("issues/app-4"))["intake_lost"], "closed");
    assert!(db.notices().is_empty());
}

// ------------------------------------------------------------------ status lines

fn item_with(state: ItemState, thin: bool, pr: Option<i64>, started: bool) -> Item {
    let db = db();
    let body = if thin { "" } else { CRITERIA };
    db.apply(&[ticket(9, "T", body)]);
    let mut i = db.item("issues/app-9");
    i.state = state;
    i.pr_number = pr;
    i.started_at = started.then_some(1);
    i
}

#[test]
fn the_lines_are_picked_up_the_pull_request_and_done_once_the_item_is_work() {
    let names = |i: &Item| -> Vec<String> {
        due(i, &cfg())
            .iter()
            .map(|l| l.text("issues/app-9"))
            .collect()
    };
    assert_eq!(
        names(&item_with(ItemState::Todo, false, None, false)),
        ["herd picked this up as item `issues/app-9`."]
    );
    // A thin issue is a card: nothing until it is filled in or started by hand.
    assert!(names(&item_with(ItemState::Todo, true, None, false)).is_empty());
    assert_eq!(
        names(&item_with(ItemState::Running, true, None, true)).len(),
        1
    );
    assert_eq!(
        names(&item_with(ItemState::Done, false, Some(34), true)),
        [
            "herd picked this up as item `issues/app-9`.",
            "Pull request: https://github.com/example-org/app/pull/34",
            "Done: item `issues/app-9` is done.",
        ]
    );
    // A closed item gets nothing.
    assert!(names(&item_with(ItemState::Closed, false, Some(34), true)).is_empty());
}

/// D9: herd posts nothing that names a person. The three lines hold no at sign, and a line
/// that would is refused before it is sent.
#[test]
fn no_status_line_names_anyone() {
    for l in [
        Line::Picked,
        Line::Pr("https://github.com/example-org/app/pull/1".into()),
        Line::Done,
    ] {
        assert!(safe(&l.text("issues/app-1")), "{l:?}");
    }
    assert!(!safe("thanks \u{40}alice"));
    assert!(!safe("thanks ＠alice"));
    assert_eq!(
        Line::Pr("u".into()).counter(&item_with(ItemState::Draft, false, Some(5), true)),
        "intake-pr:issues/app-9:5"
    );
    assert_eq!(json!(Line::Done.name()), json!("done"));
}

//! Events: cursors are the only way to read, the gap errors of wire.md
//! section 6, filters, saved consumer cursors, waiting, export and the
//! import check.

mod common;

use std::time::Duration;

use common::*;
use herd_store::model::*;
use herd_store::{check_export, Error, GapReason, Intent, IntentCheck, Store};
use serde_json::json;

fn notices(store: &Store, n: usize) {
    store
        .write(Origin::herdd(), move |tx| {
            for i in 0..n {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .field("kind", "test")
                        .field("text", format!("n{i}")),
                )?;
            }
            Ok::<_, Error>(())
        })
        .wait()
        .unwrap();
}

fn read(store: &Store, since: &str, limit: usize) -> Result<EventPage, Error> {
    store
        .events(EventQuery::since(since.parse().unwrap()).limit(limit))
        .wait()
}

fn gap(store: &Store, since: &str) -> herd_store::Gap {
    match read(store, since, 10) {
        Err(Error::Gap(g)) => g,
        other => panic!("expected a gap for {since}, got {other:?}"),
    }
}

#[test]
fn reading_by_cursor_pages_through_the_log_in_seq_order() {
    let f = fixture();
    let epoch = f.store.identity().epoch.clone();
    // An empty log: head is <epoch>:0 and a read from it returns nothing.
    assert_eq!(f.store.head().to_string(), format!("{epoch}:0"));
    let page = read(&f.store, "0", 10).unwrap();
    assert!(page.events.is_empty() && !page.more);
    assert_eq!(page.next, page.head);

    notices(&f.store, 25);
    assert_eq!(f.store.head(), Cursor::new(epoch.clone(), 25));
    let p1 = read(&f.store, "0", 10).unwrap();
    assert_eq!(
        p1.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        (1..=10).collect::<Vec<_>>()
    );
    assert_eq!((p1.next.seq, p1.head.seq, p1.more), (10, 25, true));
    let p2 = read(&f.store, &p1.next.to_string(), 10).unwrap();
    assert_eq!(p2.events[0].seq, 11);
    let p3 = read(&f.store, &p2.next.to_string(), 10).unwrap();
    assert_eq!((p3.events.len(), p3.next.seq, p3.more), (5, 25, false));
    // At the head: nothing, no error.
    let p4 = read(&f.store, &p3.next.to_string(), 10).unwrap();
    assert!(p4.events.is_empty());
    assert_eq!(p4.next, p3.next);
    // "head" returns nothing and gives the newest cursor.
    let h = read(&f.store, "head", 10).unwrap();
    assert!(h.events.is_empty());
    assert_eq!((h.next.seq, h.head.seq), (25, 25));
    // The limit is capped at 1000 and never zero.
    assert_eq!(read(&f.store, "0", 0).unwrap().events.len(), 1);
    notices(&f.store, 1100);
    assert_eq!(read(&f.store, "0", 5000).unwrap().events.len(), 1000);
    // Event ids and cursors have the forms of data.md section 2.
    let e = &p1.events[2];
    assert_eq!(e.id(), format!("{MACHINE}.{epoch}.3"));
    assert_eq!(e.cursor(&epoch).to_string(), format!("{epoch}:3"));
}

#[test]
fn gap_ahead_epoch_changed_and_pruned() {
    let f = fixture();
    let epoch = f.store.identity().epoch.clone();
    notices(&f.store, 10);

    // Past the head.
    let g = gap(&f.store, &format!("{epoch}:11"));
    assert_eq!(g.reason, GapReason::Ahead);
    assert_eq!(
        (g.oldest.to_string(), g.head.to_string()),
        (format!("{epoch}:1"), format!("{epoch}:10"))
    );
    assert!(read(&f.store, &format!("{epoch}:10"), 10).is_ok());

    // Another epoch, whatever the seq.
    let g = gap(&f.store, "00000000:3");
    assert_eq!(g.reason, GapReason::EpochChanged);
    assert_eq!(g.reason.as_str(), "epoch_changed");
    assert_eq!(g.head, Cursor::new(epoch.clone(), 10));
    let err = read(&f.store, "00000000:3", 10).unwrap_err();
    assert_eq!(err.wire_code(), "gap");

    // Prune the oldest six: events 7..10 are kept.
    let removed = f
        .store
        .prune_events(Cursor::new(epoch.clone(), 7))
        .wait()
        .unwrap();
    assert_eq!(removed, 6);
    let g = gap(&f.store, &format!("{epoch}:3"));
    assert_eq!(g.reason, GapReason::Pruned);
    assert_eq!(g.oldest, Cursor::new(epoch.clone(), 7));
    // A reader that had seen everything up to 6 missed nothing.
    let p = read(&f.store, &format!("{epoch}:6"), 10).unwrap();
    assert_eq!(
        p.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [7, 8, 9, 10]
    );
    // But one event more was removed for a reader at 5.
    assert_eq!(
        gap(&f.store, &format!("{epoch}:5")).reason,
        GapReason::Pruned
    );
    // "0" starts at the oldest event kept and never gives gap.
    let p = read(&f.store, "0", 10).unwrap();
    assert_eq!(p.events[0].seq, 7);
    // A reader continues from detail.head.
    assert!(read(&f.store, &g.head.to_string(), 10)
        .unwrap()
        .events
        .is_empty());

    // Pruning never removes the newest event, and seq keeps counting.
    let removed = f
        .store
        .prune_events(Cursor::new(epoch.clone(), 999))
        .wait()
        .unwrap();
    assert_eq!(removed, 3);
    let p = read(&f.store, "0", 10).unwrap();
    assert_eq!(p.events.iter().map(|e| e.seq).collect::<Vec<_>>(), [10]);
    notices(&f.store, 1);
    assert_eq!(f.store.head().seq, 11);
    assert!(
        f.store.verify().wait().unwrap().is_empty(),
        "a pruned log is still sound"
    );
}

#[test]
fn filters_do_not_create_gaps() {
    let f = fixture();
    f.seed(); // plan.registered, item.created x2
    notices(&f.store, 5);
    f.store
        .write(Origin::herdd(), |tx| {
            tx.transition_item("demo/a", ItemState::Running, "t", Default::default())?;
            tx.open_incident(
                IncidentKind::PrConflict,
                "pr:example-org/app#1",
                "h",
                Subject::none().with_item("demo/pr"),
                IncidentSource::Herd,
            )?;
            Ok::<_, Error>(())
        })
        .wait()
        .unwrap();
    notices(&f.store, 5);
    let head = f.store.head();
    let q = |filter: EventFilter, limit: usize| {
        f.store
            .events(EventQuery::since(Since::Zero).limit(limit).filter(filter))
            .wait()
            .unwrap()
    };
    // A prefix with `.*`.
    let p = q(
        EventFilter {
            kinds: vec!["item.*".into()],
            ..Default::default()
        },
        10,
    );
    assert_eq!(
        p.events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
        ["item.created", "item.created", "item.state"]
    );
    // `next` advanced over everything that did not match.
    assert_eq!(p.next, head);
    assert!(!p.more);
    // An exact kind plus a subject.
    let p = q(
        EventFilter {
            kinds: vec!["item.created".into()],
            item: Some("demo/pr".into()),
            ..Default::default()
        },
        10,
    );
    assert_eq!(p.events.len(), 1);
    // With a limit the page stops at the last match, and the rest follows.
    let p = q(
        EventFilter {
            kinds: vec!["notice.raised".into()],
            ..Default::default()
        },
        3,
    );
    assert_eq!(p.events.len(), 3);
    assert!(p.more);
    assert_eq!(p.next.seq, p.events[2].seq);
    let rest = f
        .store
        .events(EventQuery::after(p.next).filter(EventFilter {
            kinds: vec!["notice.raised".into()],
            ..Default::default()
        }))
        .wait()
        .unwrap();
    assert_eq!(rest.events.len(), 7);
    // Nothing matches: no events, and next is the head.
    let p = q(
        EventFilter {
            kinds: vec!["rule.fired".into()],
            ..Default::default()
        },
        10,
    );
    assert!(p.events.is_empty());
    assert_eq!(p.next, head);
    // inbox with a limit: only news (the owner's: notices), and `next` stops at the last
    // match, so an inbox read is a filter like the others.
    let p = q(
        EventFilter {
            inbox: Some(Reader::Owner),
            ..Default::default()
        },
        6,
    );
    assert_eq!(p.events.len(), 6);
    assert!(p.events.iter().all(|e| e.kind == "notice.raised"));
    assert!(p.more);
    assert_eq!(p.next.seq, p.events[5].seq);
    // inbox and another filter: both apply.
    let p = q(
        EventFilter {
            inbox: Some(Reader::Owner),
            item: Some("demo/pr".into()),
            ..Default::default()
        },
        10,
    );
    assert!(p.events.is_empty());
    assert_eq!(p.next, head);
}

#[test]
fn a_named_consumer_starts_at_head_and_moves_only_when_acked() {
    let f = fixture();
    notices(&f.store, 5);
    let poll = |ack: bool| {
        f.store
            .consumer_events("s_reader", EventFilter::default(), 10, ack)
            .wait()
            .unwrap()
    };
    // Unknown consumer: starts at the head as of its first read.
    let p = poll(false);
    assert!(p.events.is_empty());
    let saved = f
        .store
        .read(|v| v.consumer("s_reader"))
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!(
        (saved.seq, saved.epoch.as_str()),
        (5, f.store.identity().epoch.as_str())
    );

    notices(&f.store, 3);
    // Without ack nothing moves: the same events again.
    assert_eq!(poll(false).events.len(), 3);
    assert_eq!(poll(false).events.len(), 3);
    // With ack the cursor moves to `next`.
    let p = poll(true);
    assert_eq!((p.events.len(), p.next.seq), (3, 8));
    assert!(poll(true).events.is_empty());
    // events.ack: an explicit cursor.
    notices(&f.store, 4);
    let head_before = f.store.head();
    f.store
        .save_cursor("s_reader", Cursor::new(head_before.epoch.clone(), 10))
        .wait()
        .unwrap();
    assert_eq!(
        f.store.head(),
        head_before,
        "saving a cursor appends no event"
    );
    assert_eq!(
        poll(false).events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [11, 12]
    );

    // A cursor that is not a position of this log is refused.
    let err = f
        .store
        .save_cursor("s_reader", Cursor::new("00000000", 1))
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Gap(ref g) if g.reason == GapReason::EpochChanged));
    let err = f
        .store
        .save_cursor("s_reader", Cursor::new(head_before.epoch.clone(), 999))
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Gap(ref g) if g.reason == GapReason::Ahead));
    assert!(f.store.save_cursor("", f.store.head()).wait().is_err());
}

#[test]
fn a_consumer_from_an_older_epoch_gets_gap_and_continues_from_head() {
    let mut f = fixture();
    notices(&f.store, 5);
    f.store
        .consumer_events("inbox", EventFilter::default(), 10, true)
        .wait()
        .unwrap();
    let old_epoch = f.store.identity().epoch.clone();
    // The database moves to another machine: a new epoch starts.
    f.store.clone().close();
    let (store, report) = Store::open(
        herd_store::OpenOptions::new(db_path(f.dir.path()), "aaaa0000", "example")
            .clock(f.clock.clone()),
    )
    .unwrap();
    f.store = store;
    assert!(report.new_epoch);
    assert_ne!(f.store.identity().epoch, old_epoch);
    let err = f
        .store
        .consumer_events("inbox", EventFilter::default(), 10, true)
        .wait()
        .unwrap_err();
    let g = match err {
        Error::Gap(g) => g,
        other => panic!("{other:?}"),
    };
    assert_eq!(g.reason, GapReason::EpochChanged);
    f.store.save_cursor("inbox", g.head.clone()).wait().unwrap();
    assert!(f
        .store
        .consumer_events("inbox", EventFilter::default(), 10, true)
        .wait()
        .unwrap()
        .events
        .is_empty());
    // Old events keep their id; new ones carry the new machine and epoch.
    notices(&f.store, 1);
    let all = f.all_events();
    assert_eq!(all[0].id(), format!("{MACHINE}.{old_epoch}.1"));
    assert_eq!(
        all[5].id(),
        format!("aaaa0000.{}.6", f.store.identity().epoch)
    );
}

#[test]
fn waiting_for_events_wakes_on_commit_and_not_before() {
    let f = fixture();
    notices(&f.store, 2);
    let head = f.store.head();
    // Something newer already exists: at once.
    let got = f
        .store
        .wait_for_events(&Cursor::new(head.epoch.clone(), 1))
        .wait()
        .unwrap();
    assert_eq!(got, head);
    // Nothing newer: the wait times out and gives the handle back.
    let waiting = f.store.wait_for_events(&head);
    let waiting = match waiting.wait_timeout(Duration::from_millis(50)) {
        Err(w) => w,
        Ok(v) => panic!("woke without an event: {v:?}"),
    };
    // A rolled-back transaction wakes nobody.
    let _ = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.append_event(EventDraft::new(EventKind::NoticeRaised))?;
            Err::<(), _>(Error::Rule("no".into()))
        })
        .wait();
    let waiting = match waiting.wait_timeout(Duration::from_millis(50)) {
        Err(w) => w,
        Ok(v) => panic!("woke on a rollback: {v:?}"),
    };
    // A commit does.
    let store = f.store.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        notices(&store, 1);
    });
    let got = waiting
        .wait_timeout(Duration::from_secs(10))
        .ok()
        .unwrap()
        .unwrap();
    assert_eq!(got.seq, head.seq + 1);
    t.join().unwrap();
    // Gaps are told at once.
    assert!(matches!(
        f.store.wait_for_events(&Cursor::new("00000000", 0)).wait(),
        Err(Error::Gap(ref g)) if g.reason == GapReason::EpochChanged
    ));
    assert!(matches!(
        f.store.wait_for_events(&Cursor::new(head.epoch.clone(), 999)).wait(),
        Err(Error::Gap(ref g)) if g.reason == GapReason::Ahead
    ));
    // Closing the store ends a wait with Closed, not a hang.
    let waiting = f.store.wait_for_events(&f.store.head());
    f.store.clone().close();
    assert!(matches!(waiting.wait(), Err(Error::Closed)));
}

#[test]
fn export_is_json_lines_of_the_event_rows_and_the_check_reads_it_back() {
    let f = fixture();
    f.seed();
    f.store
        .write(
            Origin::session("s_x", Channel::Socket).caused_by("c_cause_01"),
            |tx| {
                tx.append_event(
                    EventDraft::new(EventKind::MessagePosted)
                        .subject(Subject::session("s_y"))
                        .field("text", "line one\nline \"two\" \u{1F980}")
                        .field("from", "s_x"),
                )
            },
        )
        .wait()
        .unwrap();
    let dest = f.dir.path().join("events.jsonl");
    let report = f.store.export_events(&dest, Since::Zero).wait().unwrap();
    assert_eq!(
        (report.events, report.first_seq, report.last_seq),
        (4, Some(1), Some(4))
    );
    assert_eq!(report.head, f.store.head());

    let text = std::fs::read_to_string(&dest).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4);
    let last: serde_json::Value = serde_json::from_str(lines[3]).unwrap();
    assert_eq!(
        last,
        json!({"seq": 4, "machine_id": MACHINE, "epoch": f.store.identity().epoch, "ts": T0,
               "kind": "message.posted", "actor_kind": "session", "actor_id": "s_x",
               "channel": "socket", "cause": "c_cause_01", "plan_id": null, "item_id": null,
               "session_id": "s_y",
               "payload": {"from": "s_x", "text": "line one\nline \"two\" \u{1F980}"}})
    );
    // The payload is the stored text, byte for byte.
    let stored = f.all_events().pop().unwrap().payload;
    assert!(lines[3].ends_with(&format!("\"payload\":{}}}", stored.as_str())));

    let check = check_export(&dest).unwrap();
    assert_eq!(
        (check.events, check.first_seq, check.last_seq),
        (4, Some(1), Some(4))
    );
    assert_eq!(check.epochs, [f.store.identity().epoch.clone()]);
    assert_eq!(check.machines, [MACHINE.to_string()]);

    // The import check: every event is in the store and equal.
    let imp = f.store.check_import(&dest).wait().unwrap();
    assert!(imp.agrees());
    assert_eq!((imp.same, imp.ahead, imp.pruned_here), (4, 0, 0));

    // An export never replaces a file, and a partial export starts after a cursor.
    assert_eq!(
        f.store
            .export_events(&dest, Since::Zero)
            .wait()
            .unwrap_err()
            .wire_code(),
        "precondition"
    );
    let tail = f.dir.path().join("tail.jsonl");
    let r = f
        .store
        .export_events(
            &tail,
            Since::Cursor(Cursor::new(f.store.identity().epoch.clone(), 2)),
        )
        .wait()
        .unwrap();
    assert_eq!((r.events, r.first_seq), (2, Some(3)));
    // Nothing but the two exports and the store's own files is left behind.
    let mut names: Vec<String> = std::fs::read_dir(f.dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "events.jsonl",
            "herd.db",
            "herd.db-shm",
            "herd.db-wal",
            "herd.db.lock",
            "tail.jsonl"
        ]
    );
}

#[test]
fn the_checks_catch_a_damaged_or_foreign_export() {
    let f = fixture();
    notices(&f.store, 6);
    let dest = f.dir.path().join("events.jsonl");
    f.store.export_events(&dest, Since::Zero).wait().unwrap();
    let good = std::fs::read_to_string(&dest).unwrap();
    let lines: Vec<&str> = good.lines().collect();
    let write = |name: &str, lines: &[String]| {
        let p = f.dir.path().join(name);
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        p
    };
    let owned: Vec<String> = lines.iter().map(|s| s.to_string()).collect();

    // A missing line is a hole in the sequence.
    let mut holed = owned.clone();
    holed.remove(2);
    let err = check_export(&write("holed.jsonl", &holed)).unwrap_err();
    assert!(
        matches!(err, Error::Verify(ref p) if p[0].contains("seq 4 follows 2")),
        "{err}"
    );
    // A truncated line.
    let mut cut = owned.clone();
    cut[5].truncate(40);
    assert!(matches!(
        check_export(&write("cut.jsonl", &cut)),
        Err(Error::Verify(_))
    ));
    // An unknown field or a wrong type.
    let mut extra = owned.clone();
    extra[0] = extra[0].replacen("{\"seq\"", "{\"surprise\":1,\"seq\"", 1);
    assert!(matches!(
        check_export(&write("extra.jsonl", &extra)),
        Err(Error::Verify(_))
    ));
    let mut typed = owned.clone();
    typed[0] = typed[0].replacen("\"seq\":1", "\"seq\":\"1\"", 1);
    assert!(matches!(
        check_export(&write("typed.jsonl", &typed)),
        Err(Error::Verify(_))
    ));

    // Well-formed, but not this store's history: one payload differs.
    let mut edited = owned.clone();
    edited[3] = edited[3].replace("\"text\":\"n3\"", "\"text\":\"changed\"");
    let p = write("edited.jsonl", &edited);
    assert!(check_export(&p).is_ok(), "the file alone is well formed");
    let imp = f.store.check_import(&p).wait().unwrap();
    assert!(!imp.agrees());
    assert_eq!((imp.same, imp.different.clone()), (5, vec![4]));

    // A file that knows more than the store.
    let mut ahead = owned.clone();
    ahead.push(owned[5].replacen("\"seq\":6", "\"seq\":7", 1));
    let imp = f
        .store
        .check_import(write("ahead.jsonl", &ahead))
        .wait()
        .unwrap();
    assert_eq!((imp.same, imp.ahead), (6, 1));
    assert!(!imp.agrees());

    // After pruning, the older lines of the file are simply older.
    f.store
        .prune_events(Cursor::new(f.store.identity().epoch.clone(), 4))
        .wait()
        .unwrap();
    let imp = f.store.check_import(&dest).wait().unwrap();
    assert_eq!((imp.pruned_here, imp.same), (3, 3));
    assert!(imp.agrees());
}

/// One write, boxed so the table test can hand different closures to one helper.
type Op = Box<dyn FnOnce(&mut herd_store::Tx<'_>) -> Result<(), Error> + Send>;

/// The events a closure appended.
fn appended(f: &Fixture, run: impl FnOnce()) -> Vec<Event> {
    let before = f.store.head();
    run();
    f.store
        .events(EventQuery::after(before).limit(1000))
        .wait()
        .unwrap()
        .events
}

fn one(events: &[Event], kind: &str) -> i64 {
    let found: Vec<&Event> = events.iter().filter(|e| e.kind == kind).collect();
    assert_eq!(found.len(), 1, "one {kind} in {events:#?}");
    found[0].seq
}

fn inbox_of(store: &Store, reader: Reader) -> Vec<i64> {
    store
        .events(
            EventQuery::since(Since::Zero)
                .limit(1000)
                .filter(EventFilter {
                    inbox: Some(reader),
                    ..Default::default()
                }),
        )
        .wait()
        .unwrap()
        .events
        .into_iter()
        .map(|e| e.seq)
        .collect()
}

#[test]
fn the_inbox_follows_who_has_news() {
    // data.md section 6 "Who has news", every rule, as a table: each row is one event and
    // the readers it is news for. Every other event is news for nobody, because each
    // reader's whole inbox must equal its rows.
    let f = fixture();
    f.seed(); // plan demo with demo/a (manual) and demo/pr (pr_merged)
    let w = |origin: Origin, op: Op| f.store.write(origin, op).wait().unwrap();
    let session = |role: Role, plan: &str, item: Option<&str>| {
        let mut s = NewSession::new("claude", Some(role));
        s.plan_id = Some(plan.into());
        s.item_id = item.map(str::to_string);
        f.store
            .write(Origin::herdd(), move |tx| tx.create_session(s))
            .wait()
            .unwrap()
            .id
    };
    f.store
        .write(Origin::owner(), |tx| {
            tx.create_plan(
                NewPlan::new("other", "Other plan"),
                EventDraft::new(EventKind::PlanRegistered),
            )?;
            tx.create_item(NewItem::new("other", "x", DoneRule::Manual))
        })
        .wait()
        .unwrap();
    let p = session(Role::Planner, "demo", None);
    let wk = session(Role::Worker, "demo", Some("demo/a"));
    let w2 = session(Role::Worker, "demo", Some("demo/pr"));
    let o = session(Role::Worker, "other", Some("other/x"));
    let r = session(Role::Reviewer, "demo", Some("demo/a"));
    let (pp, wkk, w22, oo) = (p.clone(), wk.clone(), w2.clone(), o.clone());
    w(
        Origin::herdd(),
        Box::new(move |tx| {
            tx.set_planner("demo", Some(&pp))?;
            for (s, t) in [(&wkk, "t1"), (&w22, "t2"), (&oo, "t3")] {
                tx.bind_session(s, t, &format!("p-{t}"), false)?;
                tx.start_item_run(s, None)?;
            }
            Ok(())
        }),
    );
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum R {
        P,
        W,
        W2,
        O,
        Owner,
    }
    use R::*;
    let mut table: Vec<(&str, i64, Vec<R>)> = Vec::new();

    // The worker's own milestone and report: news for its planner, not for itself.
    let wkk = wk.clone();
    let ev = appended(&f, || {
        w(
            Origin::session(wkk, Channel::Socket),
            Box::new(|tx| {
                tx.item_milestone("demo/a", Milestone::Draft, Default::default())?;
                tx.file_report("demo/a", "done so far")?;
                Ok(())
            }),
        )
    });
    table.push(("own milestone", one(&ev, "item.milestone"), vec![P]));
    table.push(("own report", one(&ev, "item.report"), vec![P]));
    // item.state to draft is news for nobody (only done and closed are).
    one(&ev, "item.state");

    // The worker's own turn end (status and signal): news for nobody.
    let wkk = wk.clone();
    let ev = appended(&f, || {
        w(
            Origin::herdd(),
            Box::new(move |tx| {
                tx.set_session_status(&wkk, SessionStatus::Working, None, None)?;
                tx.set_session_status(&wkk, SessionStatus::Idle, None, None)?;
                tx.open_incident(
                    IncidentKind::SessionTurnDone,
                    &format!("session:{wkk}"),
                    "1",
                    Subject::none(),
                    IncidentSource::Herdr,
                )?;
                Ok(())
            }),
        )
    });
    assert!(ev.iter().any(|e| e.kind == "signal.session.turn_done"));

    // A nudge typed into the worker that ends unknown: its cmd.* are news for nobody but
    // the owner (status unknown).
    let wkk = wk.clone();
    let ev = appended(&f, || {
        w(
            Origin::herdd(),
            Box::new(move |tx| {
                tx.submit_command(
                    NewCommand::new(
                        "c_nudge_w_0001",
                        CommandKind::NudgeContinue,
                        Decided::Approved,
                    )
                    .subject(Subject::session(wkk))
                    .expires_at(T0 + 3_600_000),
                )
                .map(|_| ())
            }),
        );
        let Intent::Started(run) = f
            .store
            .record_intent("c_nudge_w_0001", |_, _| Ok(IntentCheck::Go))
            .wait()
            .unwrap()
        else {
            panic!("not started")
        };
        f.store
            .finish(
                run,
                Outcome::Unknown {
                    reason: "typed, no turn".into(),
                },
            )
            .wait()
            .unwrap();
    });
    table.push(("nudge ends unknown", one(&ev, "cmd.finished"), vec![Owner]));

    // An act command the planner submitted, about another session: its cmd.finished is
    // news for the planner (by), not for the session it is about.
    let (pp, w22) = (p.clone(), w2.clone());
    let ev = appended(&f, || {
        w(
            Origin::session(pp, Channel::Socket),
            Box::new(move |tx| {
                tx.submit_command(
                    NewCommand::new("c_p_nudge_0001", CommandKind::NudgeCi, Decided::Approved)
                        .subject(Subject::session(w22))
                        .expires_at(T0 + 3_600_000),
                )
                .map(|_| ())
            }),
        );
        let Intent::Started(run) = f
            .store
            .record_intent("c_p_nudge_0001", |_, _| Ok(IntentCheck::Go))
            .wait()
            .unwrap()
        else {
            panic!("not started")
        };
        f.store
            .finish(run, Outcome::Done { result: None })
            .wait()
            .unwrap();
    });
    let finished = ev.iter().find(|e| e.kind == "cmd.finished").unwrap();
    assert_eq!(finished.payload.to_value()["by"], json!(p));
    table.push(("planner's act finished", finished.seq, vec![P]));

    // A reviewer's verdicts: fix for the live worker's item, merge for another.
    let rr = r.clone();
    let ev = appended(&f, || {
        w(
            Origin::session(rr, Channel::Socket),
            Box::new(|tx| {
                tx.item_verdict("demo/a", Verdict::Fix, "abc1234", None)?;
                tx.item_verdict("demo/pr", Verdict::Merge, "def5678", None)?;
                Ok(())
            }),
        )
    });
    let verdicts: Vec<i64> = ev
        .iter()
        .filter(|e| e.kind == "item.verdict")
        .map(|e| e.seq)
        .collect();
    table.push(("verdict fix", verdicts[0], vec![P, W]));
    table.push(("verdict merge", verdicts[1], vec![P]));

    // The planner's own report on an item of its plan: never news for its actor.
    let pp = p.clone();
    let ev = appended(&f, || {
        w(
            Origin::session(pp, Channel::Socket),
            Box::new(|tx| tx.file_report("demo/pr", "planner note").map(|_| ())),
        )
    });
    one(&ev, "item.report");

    // Messages: to the worker from the planner, to the planner from a local caller.
    let (pp, wkk) = (p.clone(), wk.clone());
    let ev = appended(&f, || {
        w(
            Origin::session(pp.clone(), Channel::Socket),
            Box::new(move |tx| {
                tx.append_event(
                    EventDraft::new(EventKind::MessagePosted)
                        .subject(Subject::session(wkk))
                        .field("from", pp.as_str())
                        .field("text", "rebase please"),
                )
                .map(|_| ())
            }),
        )
    });
    table.push(("message to the worker", one(&ev, "message.posted"), vec![W]));
    let pp = p.clone();
    let ev = appended(&f, || {
        w(
            Origin::local(Channel::Socket),
            Box::new(move |tx| {
                tx.append_event(
                    EventDraft::new(EventKind::MessagePosted)
                        .subject(Subject::session(pp))
                        .field("text", "hello planner"),
                )
                .map(|_| ())
            }),
        )
    });
    table.push((
        "message to the planner",
        one(&ev, "message.posted"),
        vec![P],
    ));

    // spool.rejected for what the second worker wrote.
    let w22 = w2.clone();
    let ev = appended(&f, || {
        w(
            Origin::herdd(),
            Box::new(move |tx| {
                tx.append_event(
                    EventDraft::new(EventKind::SpoolRejected)
                        .subject(Subject::session(w22))
                        .field("command", "c_spooled_0001")
                        .field("code", "bad_request"),
                )
                .map(|_| ())
            }),
        )
    });
    table.push(("spool rejected", one(&ev, "spool.rejected"), vec![W2]));

    // A record the planner submitted, approved by the owner: cmd.finished carries `by` but
    // the kind is no act kind, so it is no news. The item.state to done it applies is.
    let pp = p.clone();
    w(
        Origin::session(pp, Channel::Socket),
        Box::new(|tx| {
            tx.submit_command(
                NewCommand::new("c_p_done_00001", CommandKind::ItemDone, Decided::Suggested)
                    .subject(Subject::none().with_item("demo/a")),
            )
            .map(|_| ())
        }),
    );
    let ev = appended(&f, || {
        w(
            Origin::owner(),
            Box::new(|tx| {
                tx.approve_command("c_p_done_00001", Redecision::keep())?;
                tx.transition_item("demo/a", ItemState::Done, "owner", Default::default())?;
                tx.transition_item("demo/pr", ItemState::Closed, "owner", Default::default())?;
                Ok(())
            }),
        )
    });
    let finished = ev.iter().find(|e| e.kind == "cmd.finished").unwrap();
    assert_eq!(finished.payload.to_value()["by"], json!(p));
    let states: Vec<i64> = ev
        .iter()
        .filter(|e| e.kind == "item.state")
        .map(|e| e.seq)
        .collect();
    table.push(("item done", states[0], vec![P]));
    table.push(("item closed", states[1], vec![P]));

    // session.gone: of a session of the plan (news for its planner, not for the session),
    // of a session of another plan, and of the planner itself.
    let (w22, oo, pp) = (w2.clone(), o.clone(), p.clone());
    let ev = appended(&f, || {
        w(
            Origin::herdd(),
            Box::new(move |tx| {
                for s in [&w22, &oo, &pp] {
                    tx.open_incident(
                        IncidentKind::SessionGone,
                        &format!("session:{s}"),
                        "1",
                        Subject::none(),
                        IncidentSource::Herdr,
                    )?;
                }
                Ok(())
            }),
        )
    });
    let gone: Vec<&Event> = ev
        .iter()
        .filter(|e| e.kind == "signal.session.gone")
        .collect();
    // Session signals carry the session's plan and item.
    assert_eq!(
        (gone[0].plan_id.as_deref(), gone[0].item_id.as_deref()),
        (Some("demo"), Some("demo/pr"))
    );
    table.push(("gone: worker of the plan", gone[0].seq, vec![P]));

    // The other plan's worker: its milestone is news for nobody here.
    let oo = o.clone();
    appended(&f, || {
        w(
            Origin::session(oo, Channel::Socket),
            Box::new(|tx| {
                tx.item_milestone("other/x", Milestone::Draft, Default::default())
                    .map(|_| ())
            }),
        )
    });

    // A notice: the owner's.
    let ev = appended(&f, || {
        w(
            Origin::herdd(),
            Box::new(|tx| {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .field("kind", "test")
                        .field("text", "look"),
                )
                .map(|_| ())
            }),
        )
    });
    table.push(("notice", one(&ev, "notice.raised"), vec![Owner]));

    for (reader, who) in [
        (Reader::Session(p.clone()), P),
        (Reader::Session(wk.clone()), W),
        (Reader::Session(w2.clone()), W2),
        (Reader::Session(o.clone()), O),
        (Reader::Owner, Owner),
    ] {
        let want: Vec<i64> = table
            .iter()
            .filter(|(_, _, rs)| rs.contains(&who))
            .map(|(_, seq, _)| *seq)
            .collect();
        let labels: Vec<&str> = table
            .iter()
            .filter(|(_, _, rs)| rs.contains(&who))
            .map(|(l, _, _)| *l)
            .collect();
        assert_eq!(inbox_of(&f.store, reader), want, "{who:?}: {labels:?}");
    }
    // The reader is resolved from the rows as they are now: once the worker is no longer
    // live, the fix verdict is no longer news for it.
    let wkk = wk.clone();
    w(
        Origin::herdd(),
        Box::new(move |tx| tx.end_session(&wkk, SessionEnd::Lost, "gone").map(|_| ())),
    );
    assert_eq!(
        inbox_of(&f.store, Reader::Session(wk.clone())),
        table
            .iter()
            .filter(|(l, _, rs)| rs.contains(&W) && *l != "verdict fix")
            .map(|(_, seq, _)| *seq)
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_session_consumer_starts_at_its_session_started() {
    // wire.md section 6: created with the session, at the seq of its
    // session.started, so a message posted before its first read is delivered by it.
    let f = fixture();
    notices(&f.store, 3);
    let s = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.create_session(NewSession::new("claude", Some(Role::Worker)))
        })
        .wait()
        .unwrap();
    let started = f.all_events().pop().unwrap();
    assert_eq!(started.kind, "session.started");
    let id = s.id.clone();
    let saved = f
        .store
        .read(move |v| v.consumer(&id))
        .wait()
        .unwrap()
        .expect("the consumer exists before any read");
    assert_eq!(
        (saved.epoch.as_str(), saved.seq),
        (f.store.identity().epoch.as_str(), started.seq)
    );
    // A message to it, then later noise, before its first read.
    let to = s.id.clone();
    f.store
        .write(Origin::local(Channel::Socket), move |tx| {
            tx.append_event(
                EventDraft::new(EventKind::MessagePosted)
                    .subject(Subject::session(to))
                    .field("text", "first words"),
            )
        })
        .wait()
        .unwrap();
    notices(&f.store, 2);
    let inbox = EventFilter {
        inbox: Some(Reader::Session(s.id.clone())),
        ..Default::default()
    };
    let page = f
        .store
        .consumer_events(s.id.clone(), inbox.clone(), 10, true)
        .wait()
        .unwrap();
    assert_eq!(
        page.events
            .iter()
            .map(|e| e.kind.as_str())
            .collect::<Vec<_>>(),
        ["message.posted"]
    );
    assert_eq!(page.next, f.store.head());
    // Acked: the next read has nothing.
    assert!(f
        .store
        .consumer_events(s.id.clone(), inbox, 10, true)
        .wait()
        .unwrap()
        .events
        .is_empty());
}

//! Sessions: rows, binding (one session per terminal), status, the harness
//! session id rules of data.md section 5.

mod common;

use common::*;
use herd_store::inject::{CountingEntropy, ManualClock};
use herd_store::model::*;
use herd_store::{Error, OpenOptions, StatusEvents, Store};
use serde_json::json;
use std::sync::Arc;

fn start(store: &Store, harness: &'static str, role: Option<Role>) -> Session {
    store
        .write(Origin::herdd(), move |tx| {
            tx.create_session(NewSession::new(harness, role))
        })
        .wait()
        .unwrap()
}

fn session(store: &Store, id: &str) -> Session {
    let id = id.to_string();
    store.read(move |v| v.session(&id)).wait().unwrap().unwrap()
}

#[test]
fn a_session_gets_a_ulid_id_and_a_started_event() {
    let f = fixture();
    let s = start(&f.store, "claude", Some(Role::Worker));
    assert!(ids::session_id(&s.id).is_ok(), "{}", s.id);
    assert_eq!(
        (s.state, s.status),
        (SessionState::Starting, SessionStatus::Unknown)
    );
    assert_eq!(s.role.as_deref(), Some("worker"));
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "session.started");
    assert_eq!(e.session_id.as_deref(), Some(s.id.as_str()));
    assert_eq!(
        e.payload.to_value(),
        json!({"harness": "claude", "role": "worker"})
    );
    // Deterministic: the injected clock and counter make the id.
    let again = fixture();
    assert_eq!(start(&again.store, "claude", Some(Role::Worker)).id, s.id);
    // An agent herd did not start has no role.
    let u = start(&f.store, "codex", None);
    assert_eq!(u.role, None);
    // A row is never created already live or exited.
    let mut bad = NewSession::new("claude", None);
    bad.state = SessionState::Live;
    let err = f
        .store
        .write(Origin::herdd(), move |tx| tx.create_session(bad))
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Rule(_)));
}

#[test]
fn binding_makes_a_session_live_and_a_terminal_holds_one_session() {
    let f = fixture();
    let a = start(&f.store, "claude", Some(Role::Worker));
    let b = start(&f.store, "claude", Some(Role::Worker));
    let (a_id, b_id) = (a.id.clone(), b.id.clone());
    f.clock.advance(50);
    let bound = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&a_id, "term-1", "w1:p3", false)
        })
        .wait()
        .unwrap();
    assert_eq!(bound.state, SessionState::Live);
    assert_eq!(
        (
            bound.terminal_id.as_deref(),
            bound.pane_id.as_deref(),
            bound.bound_at
        ),
        (Some("term-1"), Some("w1:p3"), Some(T0 + 50))
    );
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "session.bound");
    assert_eq!(
        e.payload.to_value(),
        json!({"pane": "w1:p3", "terminal": "term-1"})
    );

    // The terminal is taken.
    let err = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&b_id, "term-1", "w1:p4", false)
        })
        .wait()
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Precondition {
                reason: "in_use",
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(session(&f.store, &b.id).state, SessionState::Starting);
    let by = f
        .store
        .read(|v| v.session_by_terminal("term-1"))
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!(by.id, a.id);

    // The same binding again writes nothing; a moved pane does.
    let head = f.store.head();
    let a_id = a.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&a_id, "term-1", "w1:p3", false)
        })
        .wait()
        .unwrap();
    assert_eq!(f.store.head(), head);
    let a_id = a.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&a_id, "term-1", "w2:p1", false)
        })
        .wait()
        .unwrap();
    assert_eq!(f.store.head().seq, head.seq + 1);
}

#[test]
fn a_restored_binding_forgets_the_permission_mode() {
    let f = fixture();
    let id = f
        .store
        .write(Origin::herdd(), |tx| {
            let mut s = NewSession::new("claude", Some(Role::Worker));
            s.perm = Some(PermMode::Reviewed);
            let s = tx.create_session(s)?;
            tx.bind_session(&s.id, "t1", "w1:p1", false)?;
            tx.end_session(&s.id, SessionEnd::Lost, "herdr restarted")?;
            Ok::<_, Error>(s.id)
        })
        .wait()
        .unwrap();
    let lost = session(&f.store, &id);
    assert_eq!(
        (
            lost.state,
            lost.terminal_id.clone(),
            lost.pane_id.clone(),
            lost.bound_at
        ),
        (
            SessionState::Lost,
            None,
            Some("w1:p1".to_string()),
            Some(T0)
        )
    );
    assert_eq!(lost.perm.as_deref(), Some("reviewed"));
    assert!(lost.ended_at.is_some());

    let id2 = id.clone();
    let back = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id2, "t9", "w3:p2", true)
        })
        .wait()
        .unwrap();
    assert_eq!(
        (back.state, back.perm.clone(), back.ended_at),
        (SessionState::Live, None, None)
    );
    let e = f.all_events().pop().unwrap();
    assert_eq!(
        e.payload.to_value(),
        json!({"pane": "w3:p2", "terminal": "t9", "restored": true})
    );

    // A session that exited on purpose is never bound again.
    let id2 = id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&id2, SessionEnd::Exited, "closed")
        })
        .wait()
        .unwrap();
    let id2 = id.clone();
    let err = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id2, "t9", "w3:p2", false)
        })
        .wait()
        .unwrap_err();
    assert!(matches!(
        err,
        Error::Precondition {
            reason: "state",
            ..
        }
    ));
    let id2 = id.clone();
    assert!(f
        .store
        .write(Origin::herdd(), move |tx| tx.end_session(
            &id2,
            SessionEnd::Lost,
            "x"
        ))
        .wait()
        .is_err());
}

/// Writes statuses one after another and returns, for each, the seq of the event appended.
#[test]
fn a_completion_reading_is_kept_without_an_event_and_a_binding_resets_it() {
    // What the observer compares herdr's `completion_seq` with: mistakes caught here are a
    // reading that leaves an event behind, a finished turn that moves no clock, and a
    // binding that keeps the counter of the agent the row had before.
    let f = fixture();
    let w = start(&f.store, "claude", Some(Role::Worker));
    assert_eq!((w.completion_seq, w.last_turn_done_at), (None, None));
    let id = w.id.clone();
    // herd's own start: the agent is new and has finished nothing.
    let bound = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, "t1", "w1:p1", false)
        })
        .wait()
        .unwrap();
    assert_eq!(bound.completion_seq, Some(0));
    let events = f.all_events().len();
    // A reading with nothing new writes the number only; a finished turn moves the clock.
    f.clock.advance(1_000);
    let id = w.id.clone();
    let read = f
        .store
        .write(Origin::herdd(), move |tx| tx.note_completion(&id, 4, false))
        .wait()
        .unwrap();
    assert_eq!(
        (read.completion_seq, read.last_turn_done_at),
        (Some(4), None)
    );
    f.clock.advance(1_000);
    let id = w.id.clone();
    let done = f
        .store
        .write(Origin::herdd(), move |tx| tx.note_completion(&id, 9, true))
        .wait()
        .unwrap();
    assert_eq!(
        (done.completion_seq, done.last_turn_done_at),
        (Some(9), Some(T0 + 2_000))
    );
    assert_eq!(f.all_events().len(), events, "a reading appends no event");
    assert_eq!(session(&f.store, &w.id).completion_seq, Some(9));
    // A pane that only moved: the live row keeps its terminal, so the agent is the one herd
    // has been reading and its counter stays, though herd did not make the binding.
    let id = w.id.clone();
    let moved = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, "t1", "w2:p5", true)
        })
        .wait()
        .unwrap();
    assert_eq!(moved.pane_id.as_deref(), Some("w2:p5"));
    assert_eq!(
        (moved.completion_seq, moved.last_turn_done_at),
        (Some(9), Some(T0 + 2_000))
    );
    // A binding herd did not make to another terminal (a restore) names an agent whose past
    // herd did not watch: the counter is unknown again, the time of the last finished turn
    // stays.
    let id = w.id.clone();
    let restored = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, "t2", "w1:p1", true)
        })
        .wait()
        .unwrap();
    assert_eq!(
        (restored.completion_seq, restored.last_turn_done_at),
        (None, Some(T0 + 2_000))
    );
    // A lost row found again holds a new agent too, whatever its terminal is called.
    let id = w.id.clone();
    let found = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.note_completion(&id, 5, false)?;
            tx.end_session(&id, SessionEnd::Lost, "test")?;
            tx.bind_session(&id, "t2", "w1:p1", true)
        })
        .wait()
        .unwrap();
    assert_eq!(found.completion_seq, None);
    // So is the counter of an agent herd did not start, and of a row that starts again.
    let u = start(&f.store, "claude", None);
    let id = u.id.clone();
    let unmanaged = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, "t3", "w1:p3", false)
        })
        .wait()
        .unwrap();
    assert_eq!(unmanaged.completion_seq, None);
    let id = w.id.clone();
    let again = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.note_completion(&id, 3, false)?;
            tx.restart_session(&id, Restart::Restart, None, None)
        })
        .wait()
        .unwrap();
    assert_eq!(again.completion_seq, None);
    assert!(f.store.verify().wait().unwrap().is_empty());
}

fn status_run(
    store: &Store,
    clock: &ManualClock,
    id: &str,
    steps: &[SessionStatus],
) -> Vec<Option<i64>> {
    steps
        .iter()
        .map(|&status| {
            let id = id.to_string();
            clock.advance(1);
            store
                .write(Origin::herdd(), move |tx| {
                    tx.set_session_status(&id, status, None, None)
                })
                .wait()
                .unwrap()
        })
        .collect()
}

#[test]
fn status_events_follow_d6() {
    // The default: into and out of blocked, and between working and
    // resting; idle and done are one resting state; unknown gives none outside blocked.
    use SessionStatus::*;
    let f = fixture();
    let s = start(&f.store, "claude", Some(Role::Worker));
    let set = |status: SessionStatus, kind: Option<BlockedKind>, text: Option<&'static str>| {
        let id = s.id.clone();
        f.clock.advance(1);
        f.store
            .write(Origin::herdd(), move |tx| {
                tx.set_session_status(&id, status, kind, text)
            })
            .wait()
            .unwrap()
    };
    let head = f.store.head().seq;
    // unknown -> working: stored, no event (unknown is not a resting state).
    assert_eq!(set(Working, None, None), None);
    assert_eq!(f.store.head().seq, head);
    assert_eq!(session(&f.store, &s.id).status, Working);
    // The same status written twice (executor and observer) writes nothing at all.
    let before = session(&f.store, &s.id);
    assert_eq!(set(Working, None, None), None);
    assert_eq!(session(&f.store, &s.id), before, "the row is not touched");
    // working -> idle: a turn ended, an event; the seq returned is the event's.
    let seq = set(Idle, None, None).expect("working to resting has an event");
    let e = f.all_events().pop().unwrap();
    assert_eq!((e.seq, e.kind.as_str()), (seq, "session.status"));
    assert_eq!(e.payload.to_value(), json!({"status": "idle"}));
    // idle -> done -> idle: one resting state, stored without an event.
    assert_eq!(set(Done, None, None), None);
    assert_eq!(session(&f.store, &s.id).status, Done);
    assert_eq!(set(Idle, None, None), None);
    // Into blocked: an event with kind and text.
    assert!(set(Blocked, Some(BlockedKind::Permission), Some("Run rm -rf?")).is_some());
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "session.status");
    assert_eq!(
        e.payload.to_value(),
        json!({"status": "blocked", "blocked_kind": "permission", "text": "Run rm -rf?"})
    );
    let row = session(&f.store, &s.id);
    assert_eq!(
        (row.blocked_kind, row.blocked_text.as_deref()),
        (Some(BlockedKind::Permission), Some("Run rm -rf?"))
    );
    // The same again: nothing.
    assert_eq!(
        set(Blocked, Some(BlockedKind::Permission), Some("Run rm -rf?")),
        None
    );
    // Out of blocked: an event, and kind and text are cleared.
    assert!(set(Working, None, None).is_some());
    let row = session(&f.store, &s.id);
    assert_eq!((row.blocked_kind, row.blocked_text), (None, None));
    // working -> done: a turn ended (done is resting too); done -> working: a new turn.
    assert!(set(Done, None, None).is_some());
    assert!(set(Working, None, None).is_some());
    // working -> unknown -> idle: no event either way (herdr unreachable, the grace).
    assert_eq!(set(Unknown, None, None), None);
    assert_eq!(set(Idle, None, None), None);
    // Blocked with no kind given is `unknown` (only herdr's screen said so); out of blocked
    // into unknown is still out of blocked.
    assert!(set(Blocked, None, None).is_some());
    assert_eq!(
        session(&f.store, &s.id).blocked_kind,
        Some(BlockedKind::Unknown)
    );
    assert!(set(Unknown, None, None).is_some());
    let kinds: Vec<String> = f
        .all_events()
        .into_iter()
        .filter(|e| e.seq > head)
        .map(|e| e.kind)
        .collect();
    assert_eq!(kinds, vec!["session.status"; 7]);
}

#[test]
fn status_events_blocked_only_switch() {
    // Behind the one switch: only into and out of blocked.
    use SessionStatus::*;
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(T0));
    let (store, _) = Store::open(
        OpenOptions::new(dir.path().join("herd.db"), MACHINE, "example")
            .clock(clock.clone())
            .entropy(Arc::new(CountingEntropy::default()))
            .status_events(StatusEvents::BlockedOnly),
    )
    .unwrap();
    let steps = [Working, Idle, Working, Done, Blocked, Working, Idle];
    let s = start(&store, "claude", Some(Role::Worker));
    let got = status_run(&store, &clock, &s.id, &steps);
    let with_event: Vec<bool> = got.iter().map(Option::is_some).collect();
    assert_eq!(
        with_event,
        [false, false, false, false, true, true, false],
        "only blocked transitions append events"
    );
    // The default store on the same steps.
    let d = fixture();
    let s = start(&d.store, "claude", Some(Role::Worker));
    let got = status_run(&d.store, &d.clock, &s.id, &steps);
    let with_event: Vec<bool> = got.iter().map(Option::is_some).collect();
    assert_eq!(with_event, [false, true, true, true, true, true, true]);
    // The switch is pure: the same table answers without a store.
    assert!(!StatusEvents::BlockedOnly.emits(Working, Idle));
    assert!(StatusEvents::BlockedAndTurns.emits(Working, Idle));
    assert!(!StatusEvents::BlockedAndTurns.emits(Idle, Done));
    assert!(!StatusEvents::BlockedAndTurns.emits(Unknown, Working));
    assert!(StatusEvents::BlockedOnly.emits(Unknown, Blocked));
}

#[test]
fn harness_session_id_rules() {
    let f = fixture();
    let s = start(&f.store, "claude", Some(Role::Worker));
    let report = |hid: &'static str, source: Option<&'static str>| {
        let id = s.id.clone();
        f.store
            .write(Origin::herdd(), move |tx| {
                tx.report_harness_session(&id, hid, source)
            })
            .wait()
            .unwrap()
    };
    // NULL: set.
    assert_eq!(report("h-1", Some("startup")), HarnessIdReport::Set);
    assert_eq!(
        session(&f.store, &s.id).harness_session_id.as_deref(),
        Some("h-1")
    );
    assert_eq!(f.kinds().last().unwrap(), "session.id_changed");
    // The same id: nothing.
    let head = f.store.head();
    assert_eq!(report("h-1", Some("startup")), HarnessIdReport::Same);
    assert_eq!(f.store.head(), head);
    // A different id from a source that does not change ids: a nested run.
    assert_eq!(report("h-nested", Some("startup")), HarnessIdReport::Nested);
    assert_eq!(report("h-nested", None), HarnessIdReport::Nested);
    assert_eq!(
        session(&f.store, &s.id).harness_session_id.as_deref(),
        Some("h-1")
    );
    assert_eq!(f.kinds().last().unwrap(), "session.nested");
    // A different id after clear, resume, compact, fork or new: replaced.
    for (i, source) in ["clear", "resume", "compact", "fork", "new"]
        .into_iter()
        .enumerate()
    {
        let hid: &'static str = Box::leak(format!("h-{}", i + 2).into_boxed_str());
        let old = session(&f.store, &s.id).harness_session_id.unwrap();
        assert_eq!(
            report(hid, Some(source)),
            HarnessIdReport::Changed { old: old.clone() }
        );
        let e = f.all_events().pop().unwrap();
        assert_eq!(
            e.payload.to_value(),
            json!({"old": old, "new": hid, "why": source})
        );
    }
    let found = f
        .store
        .read(|v| v.session_by_harness_id("claude", "h-6"))
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!(found.id, s.id);
    // Two sessions of one harness cannot carry the same id.
    let other = start(&f.store, "claude", Some(Role::Worker));
    let err = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.report_harness_session(&other.id, "h-6", Some("startup"))
        })
        .wait()
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Precondition {
                reason: "in_use",
                ..
            }
        ),
        "{err}"
    );
    let mut dup = NewSession::new("claude", None);
    dup.harness_session_id = Some("h-6".into());
    let err = f
        .store
        .write(Origin::herdd(), move |tx| tx.create_session(dup))
        .wait()
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Precondition {
                reason: "in_use",
                ..
            }
        ),
        "{err}"
    );
    // Another harness may carry the same id.
    let mut pi = NewSession::new("pi", None);
    pi.harness_session_id = Some("h-6".into());
    f.store
        .write(Origin::herdd(), move |tx| tx.create_session(pi))
        .wait()
        .unwrap();
}

#[test]
fn finishing_and_patching_a_session() {
    let f = fixture();
    let s = start(&f.store, "pi", Some(Role::Routine));
    let id = s.id.clone();
    let report = f
        .store
        .write(Origin::session(s.id.clone(), Channel::Socket), move |tx| {
            tx.finish_session(&id, Some("digest written"), Some("# Digest\n…"))
        })
        .wait()
        .unwrap()
        .unwrap();
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "session.finished");
    assert_eq!(
        e.payload.to_value(),
        json!({"text": "digest written", "report": report})
    );
    let r = f
        .store
        .read(move |v| v.report(report))
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!(
        (r.item_id, r.session_id.as_deref()),
        (None, Some(s.id.as_str()))
    );

    let id = s.id.clone();
    let (patched, changed) = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.update_session(
                &id,
                SessionPatch {
                    composer_dirty: Some(true),
                    contract_via: Some(Some(ContractVia::Hook)),
                    ..Default::default()
                },
                "typed, no turn",
            )
        })
        .wait()
        .unwrap();
    assert!(changed);
    assert!(patched.composer_dirty);
    assert_eq!(patched.contract_via.as_deref(), Some("hook"));
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.session_id.as_deref(), Some(s.id.as_str()));
    assert_eq!(e.kind, "session.changed");

    let live = f
        .store
        .read(|v| {
            v.sessions(&SessionFilter {
                states: vec![SessionState::Starting],
                ..Default::default()
            })
        })
        .wait()
        .unwrap();
    assert_eq!(live.len(), 1);
}

fn worker_for(item: &str) -> NewSession {
    let mut s = NewSession::new("claude", Some(Role::Worker));
    s.plan_id = Some("demo".into());
    s.item_id = Some(item.into());
    s
}

#[test]
fn an_item_has_one_worker_session_that_is_starting_or_live() {
    // data.md section 4, `worker_exists`.
    let f = fixture();
    f.seed();
    let create = |new: NewSession| {
        f.store
            .write(Origin::herdd(), move |tx| tx.create_session(new))
            .wait()
    };
    let first = create(worker_for("demo/a")).unwrap();
    let head = f.store.head();
    let refused = |r: Result<Session, Error>| match r {
        Err(Error::Precondition {
            reason: "worker_exists",
            message,
        }) => message,
        other => panic!("expected worker_exists, got {other:?}"),
    };
    // While the first is starting …
    let msg = refused(create(worker_for("demo/a")));
    assert!(msg.contains(&first.id), "{msg}");
    // … and while it is live.
    let id = first.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, "t1", "w1:p1", false)
        })
        .wait()
        .unwrap();
    let head = Cursor::new(head.epoch, head.seq + 1);
    refused(create(worker_for("demo/a")));
    assert_eq!(f.store.head(), head, "a refusal writes nothing");
    // Other roles, other items and imported (lost) rows are no second worker.
    let mut reviewer = worker_for("demo/a");
    reviewer.role = Some(Role::Reviewer);
    create(reviewer).unwrap();
    let other = create(worker_for("demo/pr")).unwrap();
    let mut imported = worker_for("demo/a");
    imported.state = SessionState::Lost;
    create(imported).unwrap();
    // A session moved onto an item that has a worker is one too.
    let oid = other.id.clone();
    let moved = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.update_session(
                &oid,
                SessionPatch {
                    item_id: Some(Some("demo/a".into())),
                    ..Default::default()
                },
                "moved",
            )
        })
        .wait();
    refused(moved.map(|(s, _)| s));
    assert_eq!(
        f.store.read(|v| v.startable("demo")).wait().unwrap(),
        Vec::<String>::new()
    );
    // When the worker has ended, the next one may start.
    let id = first.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&id, SessionEnd::Exited, "closed")
        })
        .wait()
        .unwrap();
    create(worker_for("demo/a")).unwrap();
}

#[test]
fn a_session_for_a_plan_or_item_that_is_not_there_is_not_found() {
    // The caller's mistake comes back as an error it can act on, not as
    // the engine's "FOREIGN KEY constraint failed".
    let f = fixture();
    f.seed();
    let head = f.store.head();
    let err = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.create_session(worker_for("demo/missing"))
        })
        .wait()
        .unwrap_err();
    assert!(
        matches!(err, Error::NotFound { what: "item", ref key } if key == "demo/missing"),
        "{err}"
    );
    assert_eq!(err.wire_code(), "not_found");
    let mut no_plan = NewSession::new("claude", Some(Role::Planner));
    no_plan.plan_id = Some("nope".into());
    let err = f
        .store
        .write(Origin::herdd(), move |tx| tx.create_session(no_plan))
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::NotFound { what: "plan", .. }), "{err}");
    assert_eq!(f.store.head(), head);

    let s = start(&f.store, "claude", None);
    let id = s.id.clone();
    let err = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.update_session(
                &id,
                SessionPatch {
                    item_id: Some(Some("demo/missing".into())),
                    ..Default::default()
                },
                "moved",
            )
        })
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::NotFound { what: "item", .. }), "{err}");
    // The same session id twice.
    let mut again = NewSession::new("claude", None);
    again.id = Some(s.id.clone());
    let err = f
        .store
        .write(Origin::herdd(), move |tx| tx.create_session(again))
        .wait()
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Precondition {
                reason: "state",
                ..
            }
        ),
        "{err}"
    );
}

fn precondition(r: Result<Session, Error>) -> &'static str {
    match r {
        Err(Error::Precondition { reason, .. }) => reason,
        other => panic!("expected a precondition, got {other:?}"),
    }
}

#[test]
fn lost_keeps_the_pane_and_exited_clears_it() {
    // data.md section 3 (`sessions.state`): lost clears the terminal and keeps
    // the pane as the last known location for order 2c; exited clears both, also from
    // starting.
    let f = fixture();
    let s = start(&f.store, "claude", Some(Role::Worker));
    let id = s.id.clone();
    f.clock.advance(10);
    let lost = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, "t1", "w1:p1", false)?;
            tx.end_session(&id, SessionEnd::Lost, "agent gone")
        })
        .wait()
        .unwrap();
    assert_eq!(lost.state, SessionState::Lost);
    assert_eq!(lost.terminal_id, None);
    assert_eq!(lost.pane_id.as_deref(), Some("w1:p1"));
    assert_eq!(lost.bound_at, Some(T0 + 10));
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "session.ended");
    assert_eq!(
        e.payload.to_value(),
        json!({"state": "lost", "why": "agent gone"})
    );
    // The terminal is free for another session; the pane alone binds nothing.
    let other = start(&f.store, "claude", Some(Role::Worker));
    let oid = other.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&oid, "t1", "w9:p9", false)
        })
        .wait()
        .unwrap();
    // Resumed, the row is starting with the pane still known; exited from starting clears
    // the pane and the time it was bound.
    let id = s.id.clone();
    let starting = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.restart_session(&id, Restart::Resume, None, None)
        })
        .wait()
        .unwrap();
    assert_eq!(starting.state, SessionState::Starting);
    assert_eq!(starting.pane_id.as_deref(), Some("w1:p1"));
    let id = s.id.clone();
    let exited = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&id, SessionEnd::Exited, "start failed")
        })
        .wait()
        .unwrap();
    assert_eq!(
        (
            exited.state,
            exited.terminal_id,
            exited.pane_id,
            exited.bound_at
        ),
        (SessionState::Exited, None, None, None)
    );
    // Exited from live clears both as well.
    let oid = other.id.clone();
    let exited = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&oid, SessionEnd::Exited, "closed")
        })
        .wait()
        .unwrap();
    assert_eq!((exited.terminal_id, exited.pane_id), (None, None));
}

#[test]
fn a_session_restarts_in_place_and_an_exited_holder_gives_its_id_up() {
    // data.md section 5, "Resume uses the row that holds the id".
    let f = fixture();
    f.seed();
    let mut new = worker_for("demo/a");
    new.perm = Some(PermMode::Reviewed);
    new.model = Some("model-a".into());
    new.harness_session_id = Some("h-1".into());
    let s = f
        .store
        .write(Origin::herdd(), move |tx| tx.create_session(new))
        .wait()
        .unwrap();
    let id = s.id.clone();
    // Resume needs a lost row; restart a live one. Neither writes anything when refused.
    let head = f.store.head();
    let try_restart = |how: Restart| {
        let id = id.clone();
        f.store
            .write(Origin::herdd(), move |tx| {
                tx.restart_session(&id, how, Some(PermMode::Unattended), None)
            })
            .wait()
    };
    assert_eq!(precondition(try_restart(Restart::Resume)), "state");
    assert_eq!(precondition(try_restart(Restart::Restart)), "state");
    assert_eq!(f.store.head(), head);

    // live -> restart: starting, unbound, perm and model as given, `restarted: true`.
    let sid = id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&sid, "t1", "w1:p1", false)?;
            tx.set_session_status(&sid, SessionStatus::Working, None, None)?;
            tx.update_session(
                &sid,
                SessionPatch {
                    composer_dirty: Some(true),
                    ..Default::default()
                },
                "typed, no turn",
            )
        })
        .wait()
        .unwrap();
    assert_eq!(precondition(try_restart(Restart::Resume)), "state");
    f.clock.advance(5);
    let sid = id.clone();
    let r = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.restart_session(&sid, Restart::Restart, Some(PermMode::Unattended), None)
        })
        .wait()
        .unwrap();
    assert_eq!(r.id, s.id, "the row is restarted in place");
    assert_eq!(r.state, SessionState::Starting);
    assert_eq!(r.terminal_id, None);
    assert_eq!(r.status, SessionStatus::Unknown);
    assert!(!r.composer_dirty);
    assert_eq!(r.perm.as_deref(), Some("unattended"));
    assert_eq!(r.model, None, "model as given");
    assert_eq!(
        (r.item_id.as_deref(), r.role.as_deref()),
        (Some("demo/a"), Some("worker"))
    );
    assert_eq!(r.harness_session_id.as_deref(), Some("h-1"));
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "session.started");
    assert_eq!(
        e.payload.to_value(),
        json!({"harness": "claude", "role": "worker", "restarted": true, "perm": "unattended"})
    );
    assert!(
        !f.kinds().contains(&"session.ended".to_string()),
        "a restart never passes through exited"
    );

    // lost -> resume: `resumed: true`; a second worker of the item blocks it.
    let sid = id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&sid, "t2", "w1:p2", false)?;
            tx.end_session(&sid, SessionEnd::Lost, "herdr restarted")
        })
        .wait()
        .unwrap();
    let second = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.create_session(worker_for("demo/a"))
        })
        .wait()
        .unwrap();
    assert_eq!(precondition(try_restart(Restart::Resume)), "worker_exists");
    let sec = second.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&sec, SessionEnd::Exited, "closed")
        })
        .wait()
        .unwrap();
    let sid = id.clone();
    let r = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.restart_session(&sid, Restart::Resume, None, Some("model-b".into()))
        })
        .wait()
        .unwrap();
    assert_eq!(
        (r.state, r.perm.clone(), r.model.as_deref()),
        (SessionState::Starting, None, Some("model-b"))
    );
    let e = f.all_events().pop().unwrap();
    assert_eq!(
        e.payload.to_value(),
        json!({"harness": "claude", "role": "worker", "resumed": true, "model": "model-b"})
    );

    // An exited holder gives its harness id up; a live or starting one cannot.
    let sid = id.clone();
    assert_eq!(
        precondition(
            f.store
                .write(Origin::herdd(), move |tx| tx.release_harness_id(&sid))
                .wait()
        ),
        "state"
    );
    let sid = id.clone();
    let released = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&sid, SessionEnd::Exited, "closed")?;
            tx.release_harness_id(&sid)
        })
        .wait()
        .unwrap();
    assert_eq!(released.harness_session_id, None);
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "session.id_changed");
    assert_eq!(
        e.payload.to_value(),
        json!({"old": "h-1", "new": null, "why": "released"})
    );
    // Released again: nothing to give up, nothing written.
    let head = f.store.head();
    let sid = id.clone();
    f.store
        .write(Origin::herdd(), move |tx| tx.release_harness_id(&sid))
        .wait()
        .unwrap();
    assert_eq!(f.store.head(), head);
    // A new row takes the id now.
    let mut taker = NewSession::new("claude", Some(Role::Planner));
    taker.harness_session_id = Some("h-1".into());
    f.store
        .write(Origin::herdd(), move |tx| tx.create_session(taker))
        .wait()
        .unwrap();
}

#[test]
fn update_session_appends_session_changed_with_the_fields_that_changed() {
    // data.md section 5: a changed field without an event of its own
    // appends session.changed with `set`; `perm` included; a no-op writes nothing.
    let f = fixture();
    f.seed();
    let s = start(&f.store, "claude", Some(Role::Worker));
    let patch = |p: SessionPatch, why: &'static str| {
        let id = s.id.clone();
        f.store
            .write(Origin::herdd(), move |tx| tx.update_session(&id, p, why))
            .wait()
            .unwrap()
    };
    let (row, changed) = patch(
        SessionPatch {
            perm: Some(Some(PermMode::Unattended)),
            name: Some(Some("worker-1".into())),
            cwd: Some(None),
            ..Default::default()
        },
        "perm_map",
    );
    assert!(changed);
    assert_eq!(row.perm.as_deref(), Some("unattended"));
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "session.changed");
    assert_eq!(e.session_id.as_deref(), Some(s.id.as_str()));
    // `cwd` was already NULL: not in `set`.
    assert_eq!(
        e.payload.to_value(),
        json!({"set": {"perm": "unattended", "name": "worker-1"}, "why": "perm_map"})
    );
    // The same values again: nothing written, changed = false.
    let head = f.store.head();
    let (again, changed) = patch(
        SessionPatch {
            perm: Some(Some(PermMode::Unattended)),
            ..Default::default()
        },
        "perm_map",
    );
    assert!(!changed);
    assert_eq!(again, row);
    assert_eq!(f.store.head(), head);
    // Clearing a value is a change to null; moving to an item carries its plan.
    let (_, changed) = patch(
        SessionPatch {
            perm: Some(None),
            plan_id: Some(Some("demo".into())),
            item_id: Some(Some("demo/a".into())),
            ..Default::default()
        },
        "moved",
    );
    assert!(changed);
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.item_id.as_deref(), Some("demo/a"));
    assert_eq!(
        e.payload.to_value(),
        json!({"set": {"perm": null, "plan_id": "demo", "item_id": "demo/a"}, "why": "moved"})
    );
    // session.changed is the event of a row change: it cannot be appended alone.
    let err = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.append_event(EventDraft::new(EventKind::SessionChanged))
        })
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Rule(_)), "{err}");
}

#[test]
fn the_live_session_of_a_pane_is_the_one_bound_last() {
    // Actor derivation (wire.md section 5).
    let f = fixture();
    let by_pane = |pane: &'static str| {
        f.store
            .read(move |v| v.live_session_by_pane(pane))
            .wait()
            .unwrap()
            .map(|s| s.id)
    };
    assert_eq!(by_pane("w1:p1"), None);
    let a = start(&f.store, "claude", Some(Role::Worker));
    let b = start(&f.store, "codex", Some(Role::Worker));
    // A starting row is not live, whatever pane it remembers.
    assert_eq!(by_pane("w1:p1"), None);
    let (aid, bid) = (a.id.clone(), b.id.clone());
    f.clock.advance(10);
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&aid, "t1", "w1:p1", false)
        })
        .wait()
        .unwrap();
    assert_eq!(by_pane("w1:p1"), Some(a.id.clone()));
    // A second live session in the same pane (a nested agent herdr reports there): the one
    // bound last.
    f.clock.advance(10);
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&bid, "t2", "w1:p1", false)
        })
        .wait()
        .unwrap();
    assert_eq!(by_pane("w1:p1"), Some(b.id.clone()));
    assert_eq!(by_pane("w1:p2"), None);
    // Lost keeps the pane id, but a lost session is not live.
    let bid = b.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&bid, SessionEnd::Lost, "gone")
        })
        .wait()
        .unwrap();
    assert_eq!(by_pane("w1:p1"), Some(a.id.clone()));
}

#[test]
fn a_session_may_be_closed_when_live_or_starting_with_a_pane_and_force() {
    let f = fixture();
    let closable = |id: &str, force: bool| {
        let id = id.to_string();
        f.store.read(move |v| v.closable(&id, force)).wait()
    };
    let s = start(&f.store, "claude", Some(Role::Worker));
    // starting without a pane: never, with or without force.
    assert_eq!(precondition(closable(&s.id, false)), "state");
    assert_eq!(precondition(closable(&s.id, true)), "state");
    let id = s.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, "t1", "w1:p1", false)
        })
        .wait()
        .unwrap();
    // live: with or without force.
    assert_eq!(closable(&s.id, false).unwrap().id, s.id);
    assert_eq!(closable(&s.id, true).unwrap().id, s.id);
    // starting with a pane (restarted in place): only with force.
    let id = s.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.restart_session(&id, Restart::Restart, None, None)
        })
        .wait()
        .unwrap();
    assert_eq!(precondition(closable(&s.id, false)), "state");
    assert_eq!(closable(&s.id, true).unwrap().state, SessionState::Starting);
    // lost and exited: never.
    let id = s.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, "t2", "w1:p1", false)?;
            tx.end_session(&id, SessionEnd::Lost, "gone")
        })
        .wait()
        .unwrap();
    assert_eq!(precondition(closable(&s.id, true)), "state");
    let id = s.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&id, SessionEnd::Exited, "closed")
        })
        .wait()
        .unwrap();
    assert_eq!(precondition(closable(&s.id, true)), "state");
    // An unknown session is not_found.
    assert!(matches!(
        closable("s_01JNOPE0000000000000000000", true),
        Err(Error::NotFound { .. })
    ));
}

#[test]
fn a_starting_row_records_the_pane_herd_created_for_it() {
    // Observation order 3 binds a start that got no answer only to an agent in this pane.
    let f = fixture();
    let s = start(&f.store, "claude", Some(Role::Worker));
    let id = s.id.clone();
    let placed = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.place_session(&id, "w1:p4", "t9", "pane created for the start")
        })
        .wait()
        .unwrap();
    assert_eq!(placed.state, SessionState::Starting);
    assert_eq!(placed.pane_id.as_deref(), Some("w1:p4"));
    assert!(placed.terminal_id.is_none());
    assert!(placed.bound_at.is_some());
    let placed_terminal = |id: &str| {
        let id = id.to_string();
        f.store
            .read(move |v| v.placed_terminal(&id))
            .wait()
            .unwrap()
    };
    // The terminal herdr gave the new pane is kept with the placement.
    assert_eq!(placed_terminal(&s.id).as_deref(), Some("t9"));
    let e = f
        .store
        .read(|v| v.events(&EventQuery::since(herd_protocol::Since::Zero)))
        .wait()
        .unwrap()
        .events
        .into_iter()
        .last()
        .unwrap();
    assert_eq!(e.kind, "session.changed");
    assert_eq!(e.payload.to_value()["set"]["pane_id"], "w1:p4");
    assert_eq!(e.payload.to_value()["terminal"], "t9");
    // Another field changed later does not hide the placement.
    let id = s.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.update_session(
                &id,
                herd_store::model::SessionPatch {
                    cwd: Some(Some("/tmp".into())),
                    ..Default::default()
                },
                "test",
            )
            .map(drop)
        })
        .wait()
        .unwrap();
    assert_eq!(placed_terminal(&s.id).as_deref(), Some("t9"));
    // A bound row takes no new pane this way, and has no placed terminal any more.
    f.clock.advance(10);
    let id = s.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, "t1", "w1:p4", false)
        })
        .wait()
        .unwrap();
    let id = s.id.clone();
    assert_eq!(
        precondition(
            f.store
                .write(Origin::herdd(), move |tx| tx
                    .place_session(&id, "w1:p5", "t10", "x"))
                .wait()
        ),
        "state"
    );
    assert_eq!(placed_terminal(&s.id), None);
    // Started again in place (`session.restart`): the row is `starting` with its last pane,
    // but the old placement is not its current one (it was bound since), so no terminal.
    f.clock.advance(10);
    let id = s.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.restart_session(&id, Restart::Restart, None, None)
                .map(drop)
        })
        .wait()
        .unwrap();
    let again = f
        .store
        .read({
            let id = s.id.clone();
            move |v| v.session(&id)
        })
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!(again.state, SessionState::Starting);
    assert_eq!(again.pane_id.as_deref(), Some("w1:p4"));
    assert_eq!(placed_terminal(&s.id), None);
}

#[test]
fn only_a_row_herd_started_and_did_not_restore_is_bound_by_herd() {
    let f = fixture();
    let own = |id: &str| {
        let id = id.to_string();
        f.store.read(move |v| v.bound_by_herd(&id)).wait().unwrap()
    };
    let managed = start(&f.store, "claude", Some(Role::Worker));
    let unmanaged = start(&f.store, "claude", None);
    assert!(!own(&managed.id), "not bound yet");
    let (m, u) = (managed.id.clone(), unmanaged.id.clone());
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&m, "t1", "w1:p1", false)?;
            tx.bind_session(&u, "t2", "w1:p2", false).map(drop)
        })
        .wait()
        .unwrap();
    assert!(own(&managed.id));
    assert!(
        !own(&unmanaged.id),
        "a row with no role: herd did not start it"
    );
    let m = managed.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&m, SessionEnd::Lost, "gone")?;
            tx.bind_session(&m, "t3", "w1:p1", true).map(drop)
        })
        .wait()
        .unwrap();
    assert!(!own(&managed.id), "restored");
}

#[test]
fn bound_restored_follows_the_newest_binding() {
    let f = fixture();
    let restored = |id: &str| {
        let id = id.to_string();
        f.store.read(move |v| v.bound_restored(&id)).wait().unwrap()
    };
    let s = start(&f.store, "claude", Some(Role::Worker));
    assert!(!restored(&s.id), "not bound yet");
    let id = s.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, "t1", "w1:p1", false).map(drop)
        })
        .wait()
        .unwrap();
    assert!(!restored(&s.id), "herd's own binding");
    let id = s.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&id, SessionEnd::Lost, "gone")?;
            tx.bind_session(&id, "t3", "w1:p1", true).map(drop)
        })
        .wait()
        .unwrap();
    assert!(restored(&s.id));
    let id = s.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&id, SessionEnd::Lost, "gone")?;
            tx.bind_session(&id, "t4", "w1:p1", false).map(drop)
        })
        .wait()
        .unwrap();
    assert!(!restored(&s.id), "bound again by herd");
}

/// Sets a session's status at the fixture's clock.
fn status_at(f: &Fixture, id: &str, at: Ms, status: SessionStatus) {
    f.clock.set(at);
    let id = id.to_string();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.set_session_status(&id, status, None, None)
        })
        .wait()
        .unwrap();
}

/// An act about `session` made by `origin` at `at` that runs and ends `done` with `result`
/// a minute later.
fn typed(
    f: &Fixture,
    origin: Origin,
    id: &str,
    kind: CommandKind,
    session: &str,
    at: Ms,
    result: serde_json::Value,
) {
    f.clock.set(at);
    let cmd = NewCommand::new(id, kind, Decided::Approved)
        .params(json!({ "session": session }))
        .subject(Subject::session(session))
        .expires_at(at + 600_000);
    let stored = f
        .store
        .write(origin, move |tx| tx.submit_command(cmd))
        .wait()
        .unwrap();
    assert!(stored.is_new());
    let run = match f
        .store
        .record_intent(id, |_, _| Ok(herd_store::IntentCheck::Go))
        .wait()
        .unwrap()
    {
        herd_store::Intent::Started(run) => run,
        herd_store::Intent::NotStarted(c) => panic!("not started: {c:?}"),
    };
    f.clock.set(at + 60_000);
    f.store
        .finish(
            run,
            Outcome::Done {
                result: Some(result),
            },
        )
        .wait()
        .unwrap();
}

#[test]
fn session_marks_read_turns_and_typing_since_a_time() {
    // The board's six-hour strip (board v2): a session's turns from its status events, the
    // owner's replies and messages, herd's nudges and wakes that were typed, each from a
    // range of an index from `since` on.
    let f = fixture();
    let s = start(&f.store, "claude", Some(Role::Worker));
    let other = start(&f.store, "claude", Some(Role::Worker));
    const M: Ms = 60_000;
    status_at(&f, &s.id, T0, SessionStatus::Idle);
    status_at(&f, &other.id, T0, SessionStatus::Idle);
    status_at(&f, &s.id, T0 + 60 * M, SessionStatus::Working);
    status_at(&f, &other.id, T0 + 65 * M, SessionStatus::Working);
    status_at(&f, &s.id, T0 + 70 * M, SessionStatus::Idle);
    typed(
        &f,
        Origin::owner(),
        "c_tl_reply_01",
        CommandKind::PaneReply,
        &s.id,
        T0 + 120 * M,
        json!({"typed": true}),
    );
    typed(
        &f,
        Origin::herdd(),
        "c_tl_nudge_01",
        CommandKind::NudgeContinue,
        &s.id,
        T0 + 180 * M,
        json!({"typed": true}),
    );
    // A wake whose news was read meanwhile typed nothing: no mark.
    typed(
        &f,
        Origin::herdd(),
        "c_tl_wake_001",
        CommandKind::SessionWake,
        &s.id,
        T0 + 185 * M,
        json!({"typed": false, "already_read": true}),
    );
    // The owner's message, from the owner's own shell.
    f.clock.set(T0 + 240 * M);
    let post = NewCommand::new("c_tl_post_001", CommandKind::MessagePost, Decided::Done)
        .params(json!({ "to": s.id, "text": "the spec moved" }))
        .subject(Subject::session(s.id.clone()));
    let stored = f
        .store
        .write(Origin::local(Channel::Socket), move |tx| {
            tx.submit_command(post)
        })
        .wait()
        .unwrap();
    assert!(stored.is_new());
    status_at(&f, &s.id, T0 + 300 * M, SessionStatus::Working);
    f.clock.set(T0 + 330 * M);

    let marks = |since: Ms, ids: Vec<String>| {
        f.store
            .read(move |v| v.session_marks(&ids, since))
            .wait()
            .unwrap()
    };
    let m = marks(T0 + 30 * M, vec![s.id.clone(), other.id.clone()]);
    assert_eq!(m.len(), 2);
    assert_eq!(m[0].session, s.id);
    assert!(!m[0].working_at_start);
    assert_eq!(
        m[0].turns,
        vec![
            (T0 + 60 * M, true),
            (T0 + 70 * M, false),
            (T0 + 300 * M, true)
        ]
    );
    assert_eq!(m[0].owner, vec![T0 + 121 * M, T0 + 240 * M]);
    assert_eq!(m[0].nudges, vec![T0 + 181 * M]);
    assert_eq!(m[1].turns, vec![(T0 + 65 * M, true)]);
    assert!(m[1].owner.is_empty() && m[1].nudges.is_empty());

    // From inside a turn: it was working at the start, and only later changes are listed.
    let m = marks(T0 + 62 * M, vec![s.id.clone()]);
    assert!(m[0].working_at_start);
    assert_eq!(m[0].turns, vec![(T0 + 70 * M, false), (T0 + 300 * M, true)]);
    // After everything: no change, still working; nothing typed.
    let m = marks(T0 + 320 * M, vec![s.id.clone(), "s_unknown".into()]);
    assert!(m[0].working_at_start && m[0].turns.is_empty() && m[0].owner.is_empty());
    assert_eq!(
        m[1],
        SessionMarks {
            session: "s_unknown".into(),
            ..SessionMarks::default()
        }
    );
}

#[test]
fn herd_holds_an_agent_herdr_restored_once_and_keeps_the_mode_it_started_in() {
    // profile.md section 5, "Sandbox": a restored binding to a new terminal is an agent herd
    // did not start; one that only moved is the agent herd started.
    let f = fixture();
    let mut new = NewSession::new("claude", Some(Role::Worker));
    new.perm = Some(PermMode::Reviewed);
    let s = f
        .store
        .write(Origin::herdd(), move |tx| tx.create_session(new))
        .wait()
        .unwrap();
    let id = s.id.clone();
    let write = |what: &'static str| {
        let id = id.clone();
        f.store
            .write(Origin::herdd(), move |tx| match what {
                "own" => tx.bind_session(&id, "t1", "w1:p1", false).map(drop),
                "moved" => tx.bind_session(&id, "t1", "w1:p2", true).map(drop),
                "restored" => tx.bind_session(&id, "t2", "w1:p2", true).map(drop),
                "hold" => tx.hold_restored(&id, "t2", "outside its sandbox").map(drop),
                _ => tx.hand_back(&id, None).map(drop),
            })
            .wait()
            .unwrap()
    };
    let read = || {
        let id = id.clone();
        f.store
            .read(move |v| {
                Ok::<_, Error>((
                    v.restored_agent(&id)?,
                    v.held_agent(&id, "t2")?,
                    v.held_for_restart(&id)?,
                    v.start_perm(&id)?,
                ))
            })
            .wait()
            .unwrap()
    };
    write("own");
    assert_eq!(read(), (false, false, false, Some(PermMode::Reviewed)));
    write("moved");
    assert_eq!(read(), (false, false, false, Some(PermMode::Reviewed)));
    write("restored");
    assert_eq!(session(&f.store, &id).perm, None, "a restore clears perm");
    assert_eq!(read(), (true, false, false, Some(PermMode::Reviewed)));
    write("hold");
    assert_eq!(read(), (true, true, true, Some(PermMode::Reviewed)));
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "session.taken_over");
    let p = e.payload.to_value();
    assert_eq!(
        (&p["by"]["kind"], &p["terminal"]),
        (&json!("herdd"), &json!("t2"))
    );
    // A hand back ends the hold; herd held this agent once, and that stays.
    write("back");
    assert_eq!(read(), (true, true, false, Some(PermMode::Reviewed)));
}

/// An agent herd did not start, live and bound as herd-observe binds a new one.
fn unmanaged(
    f: &Fixture,
    harness: &'static str,
    terminal: &'static str,
    pane: &'static str,
) -> Session {
    let s = start(&f.store, harness, None);
    let id = s.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, terminal, pane, false)
        })
        .wait()
        .unwrap()
}

fn adoption(role: Role, plan: Option<&str>, item: Option<&str>) -> Adoption {
    Adoption {
        role,
        plan: plan.map(str::to_string),
        item: item.map(str::to_string),
        name: Some("spike".into()),
        harness_session_id: None,
        harness_session_path: None,
    }
}

fn adopt(f: &Fixture, id: &str, a: Adoption) -> Result<Session, Error> {
    let id = id.to_string();
    f.store
        .write(Origin::owner(), move |tx| tx.adopt_session(&id, a))
        .wait()
}

#[test]
fn an_adopted_agent_is_herds_in_place() {
    let f = fixture();
    f.seed();
    let u = unmanaged(&f, "claude", "t1", "w1:p1");
    let before = f.store.head();
    let mut a = adoption(Role::Planner, Some("demo"), None);
    a.harness_session_id = Some("hs-adopted".into());
    let s = adopt(&f, &u.id, a).unwrap();
    assert_eq!(s.role.as_deref(), Some("planner"));
    assert_eq!(
        (s.name.as_deref(), s.plan_id.as_deref()),
        (Some("spike"), Some("demo"))
    );
    assert_eq!(s.contract_via.as_deref(), Some("first_prompt"));
    assert_eq!(
        (s.perm.as_deref(), s.harness_session_id.as_deref()),
        (None, Some("hs-adopted"))
    );
    // Same pane, same terminal, and herd's own binding now.
    assert_eq!(
        (s.terminal_id.as_deref(), s.pane_id.as_deref()),
        (Some("t1"), Some("w1:p1"))
    );
    let id = s.id.clone();
    assert!(f.store.read(move |v| v.bound_by_herd(&id)).wait().unwrap());
    let plan = f.store.read(|v| v.plan("demo")).wait().unwrap().unwrap();
    assert_eq!(plan.planner_session_id.as_deref(), Some(s.id.as_str()));
    let events: Vec<Event> = f
        .all_events()
        .into_iter()
        .filter(|e| e.seq > before.seq)
        .collect();
    let adopted = events.iter().find(|e| e.kind == "session.adopted").unwrap();
    assert_eq!(
        adopted.payload.to_value(),
        json!({"role": "planner", "name": "spike", "pane": "w1:p1", "plan": "demo"})
    );
    assert_eq!(adopted.session_id.as_deref(), Some(s.id.as_str()));
    assert!(events.iter().any(|e| e.kind == "plan.registered"));
    // Its news starts at its adoption, as a started session's starts at session.started.
    let id = s.id.clone();
    let c = f
        .store
        .read(move |v| v.consumer(&id))
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!(c.seq, adopted.seq);
    // Once herd's, there is nothing more to adopt.
    assert_eq!(
        precondition(adopt(&f, &s.id, adoption(Role::Desk, None, None))),
        "state"
    );
}

#[test]
fn a_restored_binding_becomes_herds_and_a_worker_runs_its_item() {
    let f = fixture();
    f.seed();
    let u = unmanaged(&f, "codex", "t1", "w1:p1");
    // herdr came back: the same agent, bound again as restored.
    let id = u.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&id, "t2", "w1:p1", true)
        })
        .wait()
        .unwrap();
    let s = adopt(&f, &u.id, adoption(Role::Worker, None, Some("demo/a"))).unwrap();
    assert_eq!(
        (s.plan_id.as_deref(), s.item_id.as_deref()),
        (Some("demo"), Some("demo/a"))
    );
    let id = s.id.clone();
    assert!(f.store.read(move |v| v.bound_by_herd(&id)).wait().unwrap());
    let item = f.store.read(|v| v.item("demo/a")).wait().unwrap().unwrap();
    assert_eq!(item.state, ItemState::Running);
    // The item has its worker now: no second one is adopted for it.
    let other = unmanaged(&f, "claude", "t3", "w1:p2");
    let r = adopt(&f, &other.id, adoption(Role::Worker, None, Some("demo/a")));
    assert_eq!(precondition(r), "in_use");
}

#[test]
fn adoption_refuses_what_it_cannot_give() {
    let f = fixture();
    f.seed();
    let u = unmanaged(&f, "claude", "t1", "w1:p1");
    let head = f.store.head();
    // No such plan or item.
    let e = adopt(&f, &u.id, adoption(Role::Planner, Some("nope"), None)).unwrap_err();
    assert!(matches!(e, Error::NotFound { what: "plan", .. }), "{e:?}");
    let e = adopt(&f, &u.id, adoption(Role::Worker, None, Some("demo/zz"))).unwrap_err();
    assert!(matches!(e, Error::NotFound { what: "item", .. }), "{e:?}");
    // A role adoption never gives.
    let e = adopt(&f, &u.id, adoption(Role::Reviewer, None, None)).unwrap_err();
    assert!(matches!(e, Error::Rule(_)), "{e:?}");
    // A row herd started.
    let w = start(&f.store, "claude", Some(Role::Desk));
    assert_eq!(
        precondition(adopt(&f, &w.id, adoption(Role::Desk, None, None))),
        "state"
    );
    // A row that is not live and bound.
    let gone = start(&f.store, "claude", None);
    assert_eq!(
        precondition(adopt(&f, &gone.id, adoption(Role::Desk, None, None))),
        "state"
    );
    assert_eq!(
        f.store.head().seq,
        head.seq + 2,
        "only the two starts were written"
    );
    // A plan with a live planner, and a second desk.
    let p = adopt(&f, &u.id, adoption(Role::Planner, Some("demo"), None)).unwrap();
    let two = unmanaged(&f, "claude", "t2", "w1:p2");
    let r = adopt(&f, &two.id, adoption(Role::Planner, Some("demo"), None));
    assert_eq!(precondition(r), "in_use");
    let d = start(&f.store, "claude", Some(Role::Desk));
    let did = d.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&did, "t3", "w1:p3", false)
        })
        .wait()
        .unwrap();
    assert_eq!(
        precondition(adopt(&f, &two.id, adoption(Role::Desk, None, None))),
        "in_use"
    );
    // A done item.
    let pid = p.id.clone();
    f.store
        .write(Origin::owner(), move |tx| {
            tx.end_session(&pid, SessionEnd::Exited, "closed")?;
            tx.transition_item("demo/pr", ItemState::Closed, "owner", Default::default())
        })
        .wait()
        .unwrap();
    let r = adopt(&f, &two.id, adoption(Role::Worker, None, Some("demo/pr")));
    assert_eq!(precondition(r), "state");
}

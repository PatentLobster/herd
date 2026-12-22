//! The transaction rule: rows that change and the events that describe them
//! are written in ONE transaction, and the API gives no way around it.

mod common;

use common::*;
use herd_store::model::*;
use herd_store::{Error, MilestoneOpts};
use serde_json::json;

#[test]
fn a_change_and_its_events_commit_together() {
    let f = fixture();
    f.seed();
    let before = f.store.head();
    f.store
        .write(Origin::herdd(), |tx| {
            tx.transition_item(
                "demo/a",
                ItemState::Running,
                "worker live",
                Default::default(),
            )
        })
        .wait()
        .unwrap();
    let page = f.store.events(EventQuery::after(before)).wait().unwrap();
    assert_eq!(page.events.len(), 1);
    let e = &page.events[0];
    assert_eq!(e.kind, "item.state");
    assert_eq!(
        e.payload.to_value(),
        json!({"from": "todo", "to": "running", "why": "worker live"})
    );
    assert_eq!(e.item_id.as_deref(), Some("demo/a"));
    assert_eq!(e.plan_id.as_deref(), Some("demo"));
    assert_eq!(
        (e.actor_kind.as_str(), e.channel.as_str()),
        ("herdd", "internal")
    );
    assert_eq!(e.ts, T0);
    assert_eq!(e.machine_id, MACHINE);
    assert_eq!(e.epoch, f.store.identity().epoch);
    assert_eq!(e.id(), format!("{MACHINE}.{}.{}", e.epoch, e.seq));
}

#[test]
fn an_error_after_writes_leaves_neither_rows_nor_events() {
    let f = fixture();
    f.seed();
    let head = f.store.head();
    let err = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.transition_item("demo/a", ItemState::Running, "x", Default::default())?;
            tx.append_event(EventDraft::new(EventKind::NoticeRaised).field("text", "hello"))?;
            // Not a transition of the table: refused, and everything above
            // goes with it.
            tx.transition_item("demo/a", ItemState::Todo, "x", Default::default())
        })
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
    assert_eq!(f.store.head(), head);
    let item = f.store.read(|v| v.item("demo/a")).wait().unwrap().unwrap();
    assert_eq!(item.state, ItemState::Todo);
    assert_eq!(f.store.read(|v| v.head()).wait().unwrap(), head);
}

#[test]
fn a_panic_in_the_closure_rolls_back_and_the_store_keeps_working() {
    let f = fixture();
    f.seed();
    let head = f.store.head();
    let err = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.transition_item("demo/a", ItemState::Running, "x", Default::default())?;
            if tx.now() > 0 {
                panic!("boom");
            }
            Ok::<(), Error>(())
        })
        .wait()
        .unwrap_err();
    assert!(
        matches!(err, Error::Panicked(ref m) if m == "boom"),
        "{err}"
    );
    assert_eq!(f.store.head(), head);
    // The next transaction runs normally.
    f.store
        .write(Origin::herdd(), |tx| {
            tx.transition_item("demo/a", ItemState::Running, "x", Default::default())
        })
        .wait()
        .unwrap();
    assert_eq!(f.store.head().seq, head.seq + 1);
}

#[test]
fn a_change_without_an_event_of_its_own_cannot_commit_alone() {
    let f = fixture();
    // A counter has no event of its own: alone it is refused …
    let err = f
        .store
        .write(Origin::herdd(), |tx| tx.count("acts:nudge.ci", 0))
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Rule(_)), "{err}");
    assert_eq!(
        f.store
            .read(|v| v.counter("acts:nudge.ci", 0))
            .wait()
            .unwrap(),
        0
    );
    // … and with the event of what is counted it commits.
    let n = f
        .store
        .write(Origin::rule("r1"), |tx| {
            let n = tx.count("rule:r1", 0)?;
            tx.append_event(EventDraft::new(EventKind::RuleFired).field("rule", "r1"))?;
            Ok::<_, Error>(n)
        })
        .wait()
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(f.store.read(|v| v.counter("rule:r1", 0)).wait().unwrap(), 1);
}

#[test]
fn a_command_row_never_commits_without_an_event_that_names_it() {
    let f = fixture();
    f.seed();
    // A record whose application changes nothing: the store appends the
    // fallback event itself.
    let cmd = f
        .store
        .write(Origin::local(Channel::Socket), |tx| {
            let s = tx.submit_command(
                NewCommand::new("c_noop_0001", CommandKind::ItemSet, Decided::Done)
                    .params(json!({"item": "demo/a", "set": {}})),
            )?;
            tx.set_item("demo/a", ItemPatch::default())?; // nothing to change
            Ok::<_, Error>(s.command().clone())
        })
        .wait()
        .unwrap();
    assert_eq!(cmd.status, CommandStatus::Done);
    let named: Vec<Event> = f
        .all_events()
        .into_iter()
        .filter(|e| e.cause.as_deref() == Some("c_noop_0001"))
        .collect();
    assert_eq!(named.len(), 1);
    assert_eq!(named[0].kind, "cmd.finished");

    // A record that does change something: its only event is the domain
    // event, caused by the command (data.md section 7).
    f.store
        .write(Origin::local(Channel::Socket), |tx| {
            let _ = tx.submit_command(
                NewCommand::new("c_set_00001", CommandKind::ItemSet, Decided::Done)
                    .params(json!({"item": "demo/a", "set": {"title": "T"}})),
            )?;
            tx.set_item(
                "demo/a",
                ItemPatch {
                    title: Some("T".into()),
                    ..Default::default()
                },
            )?;
            Ok::<_, Error>(())
        })
        .wait()
        .unwrap();
    let named: Vec<String> = f
        .all_events()
        .into_iter()
        .filter(|e| e.cause.as_deref() == Some("c_set_00001"))
        .map(|e| e.kind)
        .collect();
    assert_eq!(named, ["item.changed"]);
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn the_worked_example_of_data_md_is_one_transaction() {
    // A worker's `draft` milestone: the command already finished, the item
    // changed, two domain events, no cmd.* event.
    let f = fixture();
    f.seed();
    let sid = f
        .store
        .write(Origin::herdd(), |tx| {
            let mut s = NewSession::new("claude", Some(Role::Worker));
            s.plan_id = Some("demo".into());
            s.item_id = Some("demo/pr".into());
            let s = tx.create_session(s)?;
            tx.bind_session(&s.id, "t1", "w1:p3", false)?;
            tx.transition_item(
                "demo/pr",
                ItemState::Running,
                "worker live",
                Default::default(),
            )?;
            Ok::<_, Error>(s.id)
        })
        .wait()
        .unwrap();
    let before = f.store.head();
    f.clock.advance(100_000);
    f.store
        .write(Origin::session(sid.clone(), Channel::Socket), |tx| {
            let _ = tx.submit_command(
                NewCommand::new("c_01JCMD00", CommandKind::ItemMilestone, Decided::Done)
                    .params(json!({"milestone": "draft", "pr": 12}))
                    .subject(Subject::plan("demo").with_item("demo/pr")),
            )?;
            tx.set_item(
                "demo/pr",
                ItemPatch {
                    pr_number: Some(Some(12)),
                    ..Default::default()
                },
            )?;
            tx.item_milestone(
                "demo/pr",
                Milestone::Draft,
                MilestoneOpts {
                    text: Some("draft PR open".into()),
                    ..Default::default()
                },
            )
        })
        .wait()
        .unwrap();
    let page = f.store.events(EventQuery::after(before)).wait().unwrap();
    let kinds: Vec<&str> = page.events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, ["item.changed", "item.milestone", "item.state"]);
    for e in &page.events {
        assert_eq!(e.cause.as_deref(), Some("c_01JCMD00"));
        assert_eq!(e.ts, T0 + 100_000);
        assert_eq!(
            (e.actor_kind.as_str(), e.actor_id.as_str()),
            ("session", sid.as_str())
        );
    }
    assert_eq!(page.events[1].session_id.as_deref(), Some(sid.as_str()));
    assert_eq!(
        page.events[2].payload.to_value(),
        json!({"from": "running", "to": "draft", "why": "milestone draft"})
    );
    let (item, cmd, session) = f
        .store
        .read(move |v| {
            Ok::<_, Error>((
                v.item("demo/pr")?.unwrap(),
                v.command("c_01JCMD00")?.unwrap(),
                v.session(&sid)?.unwrap(),
            ))
        })
        .wait()
        .unwrap();
    assert_eq!((item.state, item.pr_number), (ItemState::Draft, Some(12)));
    assert_eq!(cmd.status, CommandStatus::Done);
    assert_eq!(cmd.finished_at, Some(T0 + 100_000));
    assert_eq!(session.last_milestone_at, Some(T0 + 100_000));
}

#[test]
fn the_value_is_delivered_only_after_the_commit() {
    // A reader that runs as soon as the write's Pending resolves must see
    // the write. (A value handed out before COMMIT would let it miss.)
    let f = fixture();
    f.seed();
    for i in 0..200 {
        let title = format!("t{i}");
        let t2 = title.clone();
        let written = f
            .store
            .write(Origin::owner(), move |tx| {
                tx.set_item(
                    "demo/a",
                    ItemPatch {
                        title: Some(t2),
                        ..Default::default()
                    },
                )
            })
            .wait()
            .unwrap();
        let read = f.store.read(|v| v.item("demo/a")).wait().unwrap().unwrap();
        assert_eq!(read.title, title);
        assert_eq!(read, written);
    }
}

#[test]
fn events_can_be_annotated_and_time_never_goes_backwards() {
    let f = fixture();
    f.seed();
    f.clock.set(T0 - 5_000); // the wall clock jumped back
    f.store
        .write(Origin::local(Channel::Spool), |tx| {
            tx.annotate("unattributed", true);
            tx.annotate("spooled_at", "2026-11-27T10:15:02.123Z");
            tx.set_item(
                "demo/a",
                ItemPatch {
                    title: Some("x".into()),
                    ..Default::default()
                },
            )
        })
        .wait()
        .unwrap();
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.payload.to_value()["unattributed"], json!(true));
    assert_eq!(
        e.payload.to_value()["spooled_at"],
        json!("2026-11-27T10:15:02.123Z")
    );
    assert_eq!(
        (e.actor_kind.as_str(), e.channel.as_str()),
        ("local", "spool")
    );
    // Not earlier than the newest event before it.
    assert_eq!(e.ts, T0);
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn an_origin_that_wire_md_does_not_allow_is_refused() {
    let f = fixture();
    let bad = Origin {
        actor: Actor {
            kind: ActorKind::Owner,
            id: String::new(),
        },
        channel: Channel::Socket, // the owner has authority on `web` only
        cause: None,
    };
    let err = f
        .store
        .write(bad, |tx| {
            tx.append_event(EventDraft::new(EventKind::NoticeRaised))
        })
        .wait()
        .unwrap_err();
    assert!(
        matches!(err, Error::Invalid { what: "origin", .. }),
        "{err}"
    );
}

fn count_kind(f: &Fixture, kind: &str) -> usize {
    f.kinds().iter().filter(|k| k.as_str() == kind).count()
}

#[test]
fn an_error_the_closure_handles_leaves_no_row_without_its_event() {
    // An import handles errors per item inside one transaction and goes
    // on. Whatever it does with an error, no half operation may commit.
    let f = fixture();
    f.seed();
    let created_before = count_kind(&f, "item.created");
    let events_before = f.all_events().len();
    let (code, made) = f
        .store
        .write(Origin::owner(), |tx| {
            let mut bad = NewItem::new("demo", "b", DoneRule::Manual);
            bad.depends_on = vec!["demo/a".into(), "demo/missing".into()];
            // The error is handled here, not returned.
            let err = tx.create_item(bad).unwrap_err();
            let ok = tx.create_item(NewItem::new("demo", "c", DoneRule::Manual))?;
            Ok::<_, Error>((err.wire_code(), ok.id))
        })
        .wait()
        .unwrap();
    assert_eq!((code, made.as_str()), ("not_found", "demo/c"));
    // The refused item left nothing: no row, no edge, no event.
    let (b, deps) = f
        .store
        .read(|v| Ok::<_, Error>((v.item("demo/b")?, v.deps("demo/b")?)))
        .wait()
        .unwrap();
    assert_eq!(b, None);
    assert!(deps.is_empty());
    assert_eq!(count_kind(&f, "item.created"), created_before + 1);
    assert_eq!(f.all_events().len(), events_before + 1);
    assert_eq!(
        f.all_events().pop().unwrap().item_id.as_deref(),
        Some("demo/c")
    );
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn an_error_the_closure_handles_leaves_no_event_without_its_row() {
    let f = fixture();
    let grant = || NewGrant {
        id: "g_away_0001".into(),
        origin: GrantOrigin::Away,
        plan_id: None,
        repo: None,
        kinds: vec![CommandKind::NudgeCi],
        level: Level::Click,
        expires_at: T0 + 3_600_000,
    };
    let code = f
        .store
        .write(Origin::owner(), move |tx| {
            tx.create_grant(grant())?;
            // The same id again, and the error is swallowed.
            let err = tx.create_grant(grant()).unwrap_err();
            Ok::<_, Error>(err.wire_code())
        })
        .wait()
        .unwrap();
    // An error the caller can act on, not the engine's text.
    assert_eq!(code, "precondition");
    assert_eq!(count_kind(&f, "grant.created"), 1);
    assert_eq!(count_kind(&f, "policy.loosened"), 1);
    assert_eq!(f.store.read(|v| v.live_grants(T0)).wait().unwrap().len(), 1);
    // Also in a transaction of its own.
    let err = f
        .store
        .write(Origin::owner(), move |tx| tx.create_grant(grant()))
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
    assert_eq!(count_kind(&f, "grant.created"), 1);
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn an_event_of_a_row_change_cannot_be_appended_alone() {
    // cmd.started for a command that does not exist, item.state for an
    // item that does not exist: such an event would claim a change that
    // never happened, and nothing can take it out of the log again.
    let f = fixture();
    f.seed();
    let head = f.store.head();
    let owned = [
        EventKind::CmdDecided,
        EventKind::CmdApproved,
        EventKind::CmdStarted,
        EventKind::CmdFinished,
        EventKind::ItemCreated,
        EventKind::ItemChanged,
        EventKind::ItemMilestone,
        EventKind::ItemState,
        EventKind::ItemReport,
        EventKind::ItemVerdict,
        EventKind::SessionStarted,
        EventKind::SessionBound,
        EventKind::SessionIdChanged,
        EventKind::SessionNested,
        EventKind::SessionFinished,
        EventKind::SessionEnded,
        EventKind::SessionStatus,
        EventKind::Signal(IncidentKind::PrCiFailed),
        EventKind::SignalClosed,
        EventKind::PolicyLoosened,
        EventKind::PolicyTightened,
        EventKind::GrantCreated,
        EventKind::GrantEnded,
        EventKind::PlanRegistered,
        EventKind::PlanImported,
        EventKind::FactChanged,
    ];
    for kind in owned {
        assert!(!kind.stands_alone(), "{kind}");
        let err = f
            .store
            .write(Origin::herdd(), move |tx| {
                tx.append_event(EventDraft::new(kind).cause("c_ghost_0001"))
            })
            .wait()
            .unwrap_err();
        assert!(matches!(err, Error::Rule(_)), "{kind}: {err}");
    }
    assert_eq!(f.store.head(), head);
    // The kinds that stand for themselves are taken.
    let alone = [
        EventKind::HerddStarted,
        EventKind::ConfigLoaded,
        EventKind::MessagePosted,
        EventKind::RuleFired,
        EventKind::RuleSkipped,
        EventKind::NoticeRaised,
        EventKind::FileWritten,
        EventKind::SpoolRejected,
        EventKind::HerdrConnected,
        EventKind::HerdrLost,
        EventKind::ForgeOk,
        EventKind::ForgeFailed,
        EventKind::SessionJudged,
        EventKind::SupervisorDecided,
    ];
    for kind in alone {
        assert!(kind.stands_alone(), "{kind}");
        f.store
            .write(Origin::herdd(), move |tx| {
                tx.append_event(EventDraft::new(kind))
            })
            .wait()
            .unwrap();
    }
    assert_eq!(f.store.head().seq, head.seq + alone.len() as i64);
    // So the store stays one that can be backed up.
    assert!(f.store.verify().wait().unwrap().is_empty());
    f.store
        .backup(f.dir.path().join("after.db"))
        .wait()
        .unwrap();
}

#[test]
fn the_event_a_caller_gives_must_be_the_event_of_that_change() {
    let f = fixture();
    f.seed();
    let head = f.store.head();
    // A plan archived "by" herdr.lost: refused, nothing written.
    let err = f
        .store
        .write(Origin::owner(), |tx| {
            tx.update_plan(
                "demo",
                PlanPatch {
                    state: Some(PlanState::Archived),
                    ..Default::default()
                },
                EventDraft::new(EventKind::HerdrLost),
            )
        })
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Rule(_)), "{err}");
    let err = f
        .store
        .write(Origin::owner(), |tx| {
            tx.create_plan(
                NewPlan::new("other", "Other"),
                EventDraft::new(EventKind::NoticeRaised),
            )
        })
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Rule(_)), "{err}");
    let err = f
        .store
        .write(Origin::owner(), |tx| {
            tx.set_policy(
                "ack:rules.toml",
                "sha256:1f2e3d",
                EventDraft::new(EventKind::NoticeRaised),
            )
        })
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Rule(_)), "{err}");
    let err = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.put_fact(
                FactSource::Git,
                "ref:example-org/app@main",
                "abc1234",
                &json!({"head": "abc1234"}),
                EventDraft::new(EventKind::ForgeOk),
            )
        })
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Rule(_)), "{err}");
    let sid = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.create_session(NewSession::new("claude", None))
        })
        .wait()
        .unwrap()
        .id;
    // update_session takes no event from its caller any more: it appends session.changed
    // itself (revision 3); tests/sessions.rs pins it.
    let head = Cursor::new(head.epoch, head.seq + 1);
    assert_eq!(f.store.head(), head);
    let plan = f.store.read(|v| v.plan("demo")).wait().unwrap().unwrap();
    assert_eq!(plan.state, PlanState::Active);

    // A patch that changes nothing writes nothing and appends nothing.
    f.clock.advance(1000);
    let same = f
        .store
        .write(Origin::owner(), |tx| {
            tx.update_plan(
                "demo",
                PlanPatch {
                    title: Some("Demo plan".into()),
                    state: Some(PlanState::Active),
                    ..Default::default()
                },
                EventDraft::new(EventKind::PlanRegistered),
            )
        })
        .wait()
        .unwrap();
    assert_eq!(same, plan, "updated_at did not move either");
    let (unchanged, changed) = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.update_session(
                &sid,
                SessionPatch {
                    composer_dirty: Some(false),
                    name: Some(None),
                    ..Default::default()
                },
                "nothing",
            )
        })
        .wait()
        .unwrap();
    assert!(!unchanged.composer_dirty && !changed);
    assert_eq!(f.store.head(), head);
}

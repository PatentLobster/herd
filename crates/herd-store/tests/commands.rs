//! Commands: client-made ids, idempotence, the statuses of data.md
//! section 7 and the three frozen rules:
//!   1. intent is committed before acting;
//!   2. an outcome that is not known ends `unknown` and is never retried;
//!   3. an expired command never runs.

mod common;

use common::*;
use herd_store::inject::Clock;
use herd_store::model::*;
use herd_store::{Error, Intent, IntentCheck, Store};
use serde_json::json;

fn submit(store: &Store, origin: Origin, cmd: NewCommand) -> Result<Submitted, Error> {
    store.write(origin, move |tx| tx.submit_command(cmd)).wait()
}

/// Stores a command that must be new.
fn put(store: &Store, origin: Origin, cmd: NewCommand) -> Command {
    match submit(store, origin, cmd).unwrap() {
        Submitted::New(c) => c,
        Submitted::Repeat(c) => panic!("{} was already stored", c.id),
    }
}

fn status(store: &Store, id: &str) -> CommandStatus {
    let id = id.to_string();
    store
        .read(move |v| v.command(&id))
        .wait()
        .unwrap()
        .unwrap()
        .status
}

fn approve(store: &Store, id: &str) -> Command {
    let id = id.to_string();
    store
        .write(Origin::owner(), move |tx| {
            tx.approve_command(&id, Redecision::keep())
        })
        .wait()
        .unwrap()
}

fn go(store: &Store, id: &str) -> Intent {
    store
        .record_intent(id, |_, _| Ok(IntentCheck::Go))
        .wait()
        .unwrap()
}

fn events_of(f: &Fixture, id: &str) -> Vec<(String, String)> {
    f.all_events()
        .into_iter()
        .filter(|e| e.cause.as_deref() == Some(id))
        .map(|e| {
            let status = e.payload.to_value()["status"]
                .as_str()
                .unwrap_or("")
                .to_string();
            (e.kind, status)
        })
        .collect()
}

#[test]
fn the_same_id_and_params_returns_the_stored_command_and_writes_nothing() {
    let f = fixture();
    let cmd = || {
        NewCommand::new("c_01JF2QA1B2C3", CommandKind::NudgeCi, Decided::Suggested)
            // Keys in another order than the first time: compared sorted.
            .params(json!({"session": "s_x", "incident": 7}))
            .expires_at(T0 + 600_000)
    };
    let first = submit(&f.store, Origin::herdd(), cmd()).unwrap();
    assert!(first.is_new());
    let head = f.store.head();

    f.clock.advance(5_000);
    let again = NewCommand::new("c_01JF2QA1B2C3", CommandKind::NudgeCi, Decided::Approved)
        .params(json!({"incident": 7, "session": "s_x"}))
        .expires_at(T0 + 999_000);
    let second = submit(&f.store, Origin::owner(), again).unwrap();
    match &second {
        Submitted::Repeat(c) => {
            // The stored row, untouched: first status, first actor, first time.
            assert_eq!(c, first.command());
            assert_eq!(c.status, CommandStatus::Suggested);
            assert_eq!(c.actor_kind, "herdd");
            assert_eq!(c.created_at, T0);
            assert_eq!(c.expires_at, Some(T0 + 600_000));
        }
        other => panic!("expected a repeat, got {other:?}"),
    }
    assert_eq!(f.store.head(), head, "a repeat appends no event");
}

#[test]
fn the_same_id_with_other_params_or_another_kind_is_id_conflict() {
    let f = fixture();
    let first = act("c_conflict_1", Decided::Suggested, T0);
    put(&f.store, Origin::herdd(), first);
    let other_params =
        act("c_conflict_1", Decided::Suggested, T0).params(json!({"session": "s_y"}));
    let err = submit(&f.store, Origin::herdd(), other_params).unwrap_err();
    assert!(
        matches!(err, Error::IdConflict { ref id } if id == "c_conflict_1"),
        "{err}"
    );
    assert_eq!(err.wire_code(), "id_conflict");

    let mut other_kind = act("c_conflict_1", Decided::Suggested, T0);
    other_kind.kind = CommandKind::NudgeConflict;
    let err = submit(&f.store, Origin::herdd(), other_kind).unwrap_err();
    assert!(matches!(err, Error::IdConflict { .. }), "{err}");
}

#[test]
fn a_repeat_inside_a_transaction_lets_the_caller_skip_the_change() {
    // The pattern a record uses: store, and apply only when new.
    let f = fixture();
    f.seed();
    let run = |store: &Store| {
        store
            .write(Origin::local(Channel::Socket), |tx| {
                let cmd = NewCommand::new("c_report_01", CommandKind::ItemReport, Decided::Done)
                    .params(json!({"item": "demo/a", "body": "done"}));
                if tx.submit_command(cmd)?.is_new() {
                    tx.file_report("demo/a", "done")?;
                }
                Ok::<_, Error>(())
            })
            .wait()
            .unwrap()
    };
    run(&f.store);
    run(&f.store);
    run(&f.store);
    let reports = f.store.read(|v| v.reports("demo/a")).wait().unwrap();
    assert_eq!(reports.len(), 1);
}

#[test]
fn the_command_row_carries_what_was_derived_not_what_was_claimed() {
    let f = fixture();
    let cmd = NewCommand::new("c_row_00001", CommandKind::SessionWake, Decided::Suggested)
        .params(json!({"session": "s_x"}))
        .subject(Subject::plan("demo").with_session("s_x"))
        .expires_at(T0 + 60_000)
        .level(Level::Click)
        .reason("level click: waiting for the owner")
        .rendered("You have news. Run: herd events");
    let origin = Origin::rule("nightly").caused_by("7f3a9c21.b4e10c55.1040");
    let c = submit(&f.store, origin, cmd).unwrap().command().clone();
    assert_eq!(c.kind, "session.wake");
    assert_eq!(c.params.as_str(), r#"{"session":"s_x"}"#);
    assert_eq!(
        (
            c.actor_kind.as_str(),
            c.actor_id.as_str(),
            c.channel.as_str()
        ),
        ("rule", "nightly", "rule")
    );
    assert_eq!(c.cause.as_deref(), Some("7f3a9c21.b4e10c55.1040"));
    assert_eq!(c.plan_id.as_deref(), Some("demo"));
    assert_eq!(c.session_id.as_deref(), Some("s_x"));
    assert_eq!((c.created_at, c.expires_at), (T0, Some(T0 + 60_000)));
    assert_eq!(c.level.as_deref(), Some("click"));
    assert_eq!(
        c.rendered.as_deref(),
        Some("You have news. Run: herd events")
    );
    assert_eq!(
        (c.started_at, c.finished_at, c.result.clone()),
        (None, None, None)
    );
    assert_eq!(c.class(), Some(CommandClass::Act));
}

#[test]
fn what_cannot_be_stored() {
    let f = fixture();
    // A bad id.
    let err = submit(
        &f.store,
        Origin::herdd(),
        act("short", Decided::Suggested, T0),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Invalid {
                what: "command id",
                ..
            }
        ),
        "{err}"
    );
    // An act command without an expiry.
    let mut no_expiry = act("c_noexpiry_1", Decided::Suggested, T0);
    no_expiry.expires_at = None;
    let err = submit(&f.store, Origin::herdd(), no_expiry).unwrap_err();
    assert!(
        matches!(
            err,
            Error::Invalid {
                what: "expires_at",
                ..
            }
        ),
        "{err}"
    );
    // An act command stored as already done: intent must come first.
    let err = submit(
        &f.store,
        Origin::herdd(),
        act("c_actdone_01", Decided::Done, T0),
    )
    .unwrap_err();
    assert!(matches!(err, Error::Rule(_)), "{err}");
    // A loosening that waits for the owner needs an expiry too.
    let loosen = NewCommand::new("c_loosen_01", CommandKind::GrantCreate, Decided::Suggested);
    let err = submit(&f.store, Origin::local(Channel::Socket), loosen).unwrap_err();
    assert!(
        matches!(
            err,
            Error::Invalid {
                what: "expires_at",
                ..
            }
        ),
        "{err}"
    );
    // A record waiting `approved`: records are applied when approved.
    let rec = NewCommand::new("c_recappr_01", CommandKind::ItemDone, Decided::Approved);
    let err = submit(&f.store, Origin::owner(), rec).unwrap_err();
    assert!(matches!(err, Error::Rule(_)), "{err}");
    // Nothing of the above left a row.
    assert_eq!(f.store.stats().wait().unwrap().counts.commands, 0);
}

#[test]
fn an_act_command_walks_decided_approved_started_finished() {
    let f = fixture();
    put(
        &f.store,
        Origin::herdd(),
        act("c_walk_0001", Decided::Suggested, T0),
    );
    assert_eq!(status(&f.store, "c_walk_0001"), CommandStatus::Suggested);

    f.clock.advance(1_000);
    assert_eq!(
        approve(&f.store, "c_walk_0001").status,
        CommandStatus::Approved
    );

    f.clock.advance(1_000);
    let run = match go(&f.store, "c_walk_0001") {
        Intent::Started(run) => run,
        Intent::NotStarted(c) => panic!("not started: {c:?}"),
    };
    assert_eq!(run.command().status, CommandStatus::Running);
    assert_eq!(run.command().started_at, Some(T0 + 2_000));

    f.clock.advance(1_000);
    let done = f
        .store
        .finish(
            run,
            Outcome::Done {
                result: Some(json!({"typed": true})),
            },
        )
        .wait()
        .unwrap();
    assert_eq!(done.status, CommandStatus::Done);
    assert_eq!(done.finished_at, Some(T0 + 3_000));
    assert_eq!(done.result.unwrap().to_value(), json!({"typed": true}));

    assert_eq!(
        events_of(&f, "c_walk_0001"),
        [
            ("cmd.decided".to_string(), "suggested".to_string()),
            ("cmd.approved".to_string(), "approved".to_string()),
            ("cmd.started".to_string(), "running".to_string()),
            ("cmd.finished".to_string(), "done".to_string()),
        ]
    );
}

#[test]
fn rule_1_intent_is_committed_before_the_caller_can_act() {
    // When the caller holds a Running, another connection already sees the
    // command `running` with its cmd.started event.
    let f = fixture();
    for i in 0..50 {
        let id = format!("c_intent_{i:03}");
        put(&f.store, Origin::owner(), act(&id, Decided::Approved, T0));
        let run = match go(&f.store, &id) {
            Intent::Started(run) => run,
            Intent::NotStarted(c) => panic!("not started: {c:?}"),
        };
        let id2 = id.clone();
        let (seen, caused) = f
            .store
            .read(move |v| Ok::<_, Error>((v.command(&id2)?.unwrap(), v.events_caused_by(&id2)?)))
            .wait()
            .unwrap();
        assert_eq!(seen.status, CommandStatus::Running);
        assert_eq!(caused, 2, "cmd.decided and cmd.started are committed");
        f.store
            .finish(run, Outcome::Done { result: None })
            .wait()
            .unwrap();
    }
}

#[test]
fn rule_1_a_refused_intent_starts_nothing() {
    let f = fixture();
    put(
        &f.store,
        Origin::owner(),
        act("c_check_001", Decided::Approved, T0),
    );
    let out = f
        .store
        .record_intent("c_check_001", |_, _| {
            Ok(IntentCheck::Refuse {
                reason: "precondition".into(),
            })
        })
        .wait()
        .unwrap();
    match out {
        Intent::NotStarted(c) => {
            assert_eq!(c.status, CommandStatus::Refused);
            assert_eq!(c.reason.as_deref(), Some("precondition"));
        }
        Intent::Started(_) => panic!("must not start"),
    }
    // decide() below click at intent: back to suggested, not started.
    put(
        &f.store,
        Origin::owner(),
        act("c_check_002", Decided::Approved, T0),
    );
    let out = f
        .store
        .record_intent("c_check_002", |_, _| {
            Ok(IntentCheck::BackToSuggested {
                reason: "level suggest".into(),
                again: Redecision::new(Level::Suggest, json!({"rule": "night"})),
            })
        })
        .wait()
        .unwrap();
    assert!(matches!(out, Intent::NotStarted(ref c) if c.status == CommandStatus::Suggested));
    // An error in the check writes nothing at all.
    put(
        &f.store,
        Origin::owner(),
        act("c_check_003", Decided::Approved, T0),
    );
    let err = f
        .store
        .record_intent("c_check_003", |_, _| {
            Err(Error::Rule("check blew up".into()))
        })
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Rule(_)));
    assert_eq!(status(&f.store, "c_check_003"), CommandStatus::Approved);
}

#[test]
fn rule_1_only_approved_act_commands_can_start() {
    let f = fixture();
    put(
        &f.store,
        Origin::herdd(),
        act("c_sugg_0001", Decided::Suggested, T0),
    );
    assert!(matches!(
        go(&f.store, "c_sugg_0001"),
        Intent::NotStarted(ref c) if c.status == CommandStatus::Suggested
    ));
    // A record is never `running`.
    let rec = NewCommand::new("c_rec_00001", CommandKind::ItemDone, Decided::Suggested);
    put(&f.store, Origin::local(Channel::Socket), rec);
    let err = f
        .store
        .record_intent("c_rec_00001", |_, _| Ok(IntentCheck::Go))
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Rule(_)), "{err}");
    // A command that is already running cannot be started twice.
    put(
        &f.store,
        Origin::owner(),
        act("c_twice_001", Decided::Approved, T0),
    );
    let run = match go(&f.store, "c_twice_001") {
        Intent::Started(r) => r,
        _ => panic!(),
    };
    assert!(matches!(
        go(&f.store, "c_twice_001"),
        Intent::NotStarted(ref c) if c.status == CommandStatus::Running
    ));
    f.store
        .finish(run, Outcome::Done { result: None })
        .wait()
        .unwrap();
    // Unknown id.
    let err = f
        .store
        .record_intent("c_nope_0001", |_, _| Ok(IntentCheck::Go))
        .wait()
        .unwrap_err();
    assert_eq!(err.wire_code(), "not_found");
}

#[test]
fn rule_2_running_at_restart_becomes_unknown_and_is_never_retried() {
    let mut f = fixture();
    put(
        &f.store,
        Origin::owner(),
        act("c_crash_001", Decided::Approved, T0),
    );
    put(
        &f.store,
        Origin::owner(),
        act("c_wait_0001", Decided::Approved, T0),
    );
    let run = match go(&f.store, "c_crash_001") {
        Intent::Started(r) => r,
        _ => panic!(),
    };
    // herdd dies with the command running: the token is lost with it.
    std::mem::forget(run);
    f.clock.advance(10_000);
    f.reopen();

    let unknown: Vec<&str> = f
        .report
        .became_unknown
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    assert_eq!(unknown, ["c_crash_001"]);
    let c = &f.report.became_unknown[0];
    assert_eq!(c.status, CommandStatus::Unknown);
    assert_eq!(c.finished_at, Some(T0 + 10_000));
    assert_eq!(
        c.reason.as_deref(),
        Some("herdd stopped while this command was running")
    );
    // No side effect happened for the approved one: it goes back to the executor.
    let approved: Vec<&str> = f.report.approved.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(approved, ["c_wait_0001"]);
    // One cmd.finished for the unknown command.
    assert_eq!(
        events_of(&f, "c_crash_001").last().unwrap(),
        &("cmd.finished".to_string(), "unknown".to_string())
    );

    // Never retried: nothing moves an unknown command.
    assert!(matches!(
        go(&f.store, "c_crash_001"),
        Intent::NotStarted(ref c) if c.status == CommandStatus::Unknown
    ));
    let err = f
        .store
        .write(Origin::owner(), |tx| {
            tx.approve_command("c_crash_001", Redecision::keep())
        })
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Precondition { .. }));
    assert_eq!(status(&f.store, "c_crash_001"), CommandStatus::Unknown);
    // Opening again does not touch it a second time.
    let head = f.store.head();
    f.reopen();
    assert!(f.report.became_unknown.is_empty());
    assert_eq!(f.store.head(), head);
}

#[test]
fn rule_2_an_outcome_nobody_reported_is_unknown() {
    let f = fixture();
    // The executor says so itself.
    put(
        &f.store,
        Origin::owner(),
        act("c_typed_001", Decided::Approved, T0),
    );
    let run = match go(&f.store, "c_typed_001") {
        Intent::Started(r) => r,
        _ => panic!(),
    };
    let c = f
        .store
        .finish(
            run,
            Outcome::Unknown {
                reason: "text typed, no turn started".into(),
            },
        )
        .wait()
        .unwrap();
    assert_eq!(c.status, CommandStatus::Unknown);

    // The executor drops the token without reporting.
    put(
        &f.store,
        Origin::owner(),
        act("c_dropped_1", Decided::Approved, T0),
    );
    let run = match go(&f.store, "c_dropped_1") {
        Intent::Started(r) => r,
        _ => panic!(),
    };
    drop(run);
    // The drop queued a write; any later call is behind it.
    f.store
        .write(Origin::herdd(), |_| Ok::<(), Error>(()))
        .wait()
        .unwrap();
    let id = "c_dropped_1".to_string();
    let c = f
        .store
        .read(move |v| v.command(&id))
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!(c.status, CommandStatus::Unknown);
    assert!(c.reason.unwrap().contains("without reporting"));

    // A failure that is known is `failed`, not `unknown`.
    put(
        &f.store,
        Origin::owner(),
        act("c_failed_01", Decided::Approved, T0),
    );
    let run = match go(&f.store, "c_failed_01") {
        Intent::Started(r) => r,
        _ => panic!(),
    };
    let c = f
        .store
        .finish(
            run,
            Outcome::Failed {
                reason: "wt exit 4".into(),
                result: Some(json!({"code": "in_use"})),
            },
        )
        .wait()
        .unwrap();
    assert_eq!(c.status, CommandStatus::Failed);
    assert_eq!(c.reason.as_deref(), Some("wt exit 4"));
}

#[test]
fn rule_3_an_expired_command_never_runs() {
    let f = fixture();
    put(
        &f.store,
        Origin::owner(),
        act("c_expire_01", Decided::Approved, T0),
    );
    put(
        &f.store,
        Origin::herdd(),
        act("c_expire_02", Decided::Suggested, T0),
    );
    put(
        &f.store,
        Origin::owner(),
        act("c_expire_03", Decided::Approved, T0),
    );

    // Exactly at the expiry: too late (S5 needs expires_at > now).
    f.clock.set(T0 + 3_600_000);
    let out = go(&f.store, "c_expire_01");
    match out {
        Intent::NotStarted(c) => {
            assert_eq!(c.status, CommandStatus::Expired);
            assert_eq!(c.started_at, None);
            assert_eq!(c.finished_at, Some(T0 + 3_600_000));
        }
        Intent::Started(_) => panic!("an expired command ran"),
    }
    // Approving an expired suggestion is refused with `expired`.
    let err = f
        .store
        .write(Origin::owner(), |tx| {
            tx.approve_command("c_expire_02", Redecision::keep())
        })
        .wait()
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Precondition {
                reason: "expired",
                ..
            }
        ),
        "{err}"
    );
    // The sweep (S7) ends the rest, one cmd.finished each.
    let swept = f
        .store
        .write(Origin::herdd(), |tx| tx.expire_commands())
        .wait()
        .unwrap();
    let ids: Vec<&str> = swept.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["c_expire_02", "c_expire_03"]);
    for id in ["c_expire_01", "c_expire_02", "c_expire_03"] {
        assert_eq!(status(&f.store, id), CommandStatus::Expired);
        assert_eq!(
            events_of(&f, id).last().unwrap(),
            &("cmd.finished".to_string(), "expired".to_string())
        );
        assert!(matches!(go(&f.store, id), Intent::NotStarted(_)));
    }
    // One millisecond before the expiry it would have run.
    f.clock.set(T0 + 3_600_000);
    put(
        &f.store,
        Origin::owner(),
        act("c_intime_01", Decided::Approved, T0 + 3_600_000),
    );
    f.clock.set(T0 + 7_199_999);
    assert!(matches!(go(&f.store, "c_intime_01"), Intent::Started(_)));
}

#[test]
fn pause_stops_acts_and_resume_approves_nothing() {
    let f = fixture();
    assert!(!f.store.read(|v| v.paused()).wait().unwrap());
    put(
        &f.store,
        Origin::owner(),
        act("c_pause_001", Decided::Approved, T0),
    );
    put(
        &f.store,
        Origin::owner(),
        act("c_pause_002", Decided::Approved, T0),
    );
    put(
        &f.store,
        Origin::herdd(),
        act("c_pause_003", Decided::Suggested, T0),
    );

    let moved = f
        .store
        .write(Origin::local(Channel::Socket), |tx| {
            tx.set_pause(true, Some("lunch"))
        })
        .wait()
        .unwrap();
    let ids: Vec<&str> = moved.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["c_pause_001", "c_pause_002"]);
    assert!(moved
        .iter()
        .all(|c| c.status == CommandStatus::Suggested && c.reason.as_deref() == Some("paused")));
    assert!(f.store.read(|v| v.paused()).wait().unwrap());
    let pause = f.store.read(|v| v.policy("pause")).wait().unwrap().unwrap();
    assert_eq!(pause.value, "1");
    // The row points at the event that set it.
    let ev = f
        .all_events()
        .into_iter()
        .find(|e| e.seq == pause.cause_seq)
        .unwrap();
    assert_eq!(ev.kind, "policy.tightened");
    assert_eq!(
        ev.payload.to_value(),
        json!({"what": "pause", "detail": "lunch"})
    );

    // While paused: an approval leaves the command suggested …
    assert_eq!(
        approve(&f.store, "c_pause_003").status,
        CommandStatus::Suggested
    );
    // … and a command that is somehow approved is sent back, not started.
    put(
        &f.store,
        Origin::owner(),
        act("c_pause_004", Decided::Approved, T0),
    );
    assert!(matches!(
        go(&f.store, "c_pause_004"),
        Intent::NotStarted(ref c) if c.status == CommandStatus::Suggested
            && c.reason.as_deref() == Some("paused")
    ));
    // Pausing twice changes nothing.
    let head = f.store.head();
    f.store
        .write(Origin::owner(), |tx| tx.set_pause(true, None))
        .wait()
        .unwrap();
    assert_eq!(f.store.head(), head);

    // Resume: nothing becomes approved by itself.
    f.store
        .write(Origin::owner(), |tx| tx.set_pause(false, None))
        .wait()
        .unwrap();
    assert!(!f.store.read(|v| v.paused()).wait().unwrap());
    for id in ["c_pause_001", "c_pause_002", "c_pause_003", "c_pause_004"] {
        assert_eq!(status(&f.store, id), CommandStatus::Suggested);
    }
    assert_eq!(f.kinds().last().unwrap(), "policy.loosened");
    // Now an approval works again.
    assert_eq!(
        approve(&f.store, "c_pause_001").status,
        CommandStatus::Approved
    );
    assert!(matches!(go(&f.store, "c_pause_001"), Intent::Started(_)));
}

#[test]
fn a_record_that_needs_the_owner_is_applied_in_the_approving_transaction() {
    let f = fixture();
    f.seed();
    // From a shell: `item.done` is owner-confirmed, so it is stored suggested.
    let cmd = NewCommand::new("c_done_0001", CommandKind::ItemDone, Decided::Suggested)
        .params(json!({"item": "demo/a", "reason": "landed by hand"}))
        .subject(Subject::plan("demo").with_item("demo/a"));
    put(&f.store, Origin::local(Channel::Socket), cmd);
    assert_eq!(
        f.store
            .read(|v| v.item("demo/a"))
            .wait()
            .unwrap()
            .unwrap()
            .state,
        ItemState::Todo
    );

    let cmd = f
        .store
        .write(Origin::owner(), |tx| {
            let cmd = tx.approve_command("c_done_0001", Redecision::keep())?;
            tx.transition_item(
                "demo/a",
                ItemState::Done,
                "item.done",
                TransitionData {
                    done_ref: Some("manual:landed by hand".into()),
                    ..Default::default()
                },
            )?;
            Ok::<_, Error>(cmd)
        })
        .wait()
        .unwrap();
    assert_eq!(cmd.status, CommandStatus::Done);
    let item = f.store.read(|v| v.item("demo/a")).wait().unwrap().unwrap();
    assert_eq!(item.state, ItemState::Done);
    assert_eq!(item.done_ref.as_deref(), Some("manual:landed by hand"));
    let evs: Vec<String> = events_of(&f, "c_done_0001")
        .into_iter()
        .map(|e| e.0)
        .collect();
    assert_eq!(
        evs,
        ["cmd.decided", "cmd.approved", "cmd.finished", "item.state"]
    );
    // The item.state event is the owner's, caused by the command.
    let e = f.all_events().pop().unwrap();
    assert_eq!(
        (e.kind.as_str(), e.actor_kind.as_str(), e.channel.as_str()),
        ("item.state", "owner", "web")
    );
}

#[test]
fn dismiss_refuse_and_the_terminal_statuses_stay_put() {
    let f = fixture();
    put(
        &f.store,
        Origin::herdd(),
        act("c_dismiss_1", Decided::Suggested, T0),
    );
    let c = f
        .store
        .write(Origin::owner(), |tx| tx.dismiss_command("c_dismiss_1"))
        .wait()
        .unwrap();
    assert_eq!(c.status, CommandStatus::Dismissed);
    assert_eq!(c.finished_at, Some(T0));

    // Stored refused or observed: terminal at once, with cmd.decided.
    let refused = act("c_refused_1", Decided::Refused, T0).reason("level_off");
    let c = submit(&f.store, Origin::herdd(), refused)
        .unwrap()
        .command()
        .clone();
    assert_eq!(
        (c.status, c.finished_at),
        (CommandStatus::Refused, Some(T0))
    );
    let c = submit(
        &f.store,
        Origin::herdd(),
        act("c_observed1", Decided::Observed, T0),
    )
    .unwrap()
    .command()
    .clone();
    assert_eq!(c.status, CommandStatus::Observed);
    assert_eq!(
        events_of(&f, "c_observed1"),
        [("cmd.decided".to_string(), "observed".to_string())]
    );

    // No operation moves a terminal command.
    for id in ["c_dismiss_1", "c_refused_1", "c_observed1"] {
        let before = status(&f.store, id);
        let id2 = id.to_string();
        assert!(f
            .store
            .write(Origin::owner(), move |tx| tx
                .approve_command(&id2, Redecision::keep()))
            .wait()
            .is_err());
        let id2 = id.to_string();
        assert!(f
            .store
            .write(Origin::owner(), move |tx| tx.dismiss_command(&id2))
            .wait()
            .is_err());
        let id2 = id.to_string();
        assert!(f
            .store
            .write(Origin::owner(), move |tx| tx.refuse_command(&id2, "x"))
            .wait()
            .is_err());
        assert!(matches!(go(&f.store, id), Intent::NotStarted(_)));
        assert_eq!(status(&f.store, id), before);
    }
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn commands_are_listed_by_status_and_by_item() {
    let f = fixture();
    f.seed();
    for (i, d) in [Decided::Suggested, Decided::Approved, Decided::Suggested]
        .into_iter()
        .enumerate()
    {
        f.clock.advance(1);
        let cmd = act(&format!("c_list_{i:04}"), d, T0)
            .subject(Subject::plan("demo").with_item("demo/a"));
        put(&f.store, Origin::owner(), cmd);
    }
    let suggested = f
        .store
        .read(|v| {
            v.commands(&CommandFilter {
                statuses: vec![CommandStatus::Suggested],
                ..Default::default()
            })
        })
        .wait()
        .unwrap();
    let ids: Vec<&str> = suggested.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["c_list_0000", "c_list_0002"]);
    let of_item = f
        .store
        .read(|v| {
            v.commands(&CommandFilter {
                item: Some("demo/a".into()),
                ..Default::default()
            })
        })
        .wait()
        .unwrap();
    assert_eq!(of_item.len(), 3);
}

#[test]
fn an_act_stored_while_paused_waits_for_the_owner_and_a_resume_starts_nothing() {
    // data.md section 7: "While paused, new act commands are stored
    // `suggested` with reason `paused`, the owner's own requests included.
    // … Resuming approves nothing."
    let f = fixture();
    let pause = |on: bool| {
        f.store
            .write(Origin::owner(), move |tx| tx.set_pause(on, None))
            .wait()
            .unwrap()
    };
    // Order 1: paused first, then the command arrives already approved.
    pause(true);
    let held = put(
        &f.store,
        Origin::owner(),
        act("c_held_0001", Decided::Approved, T0),
    );
    assert_eq!(held.status, CommandStatus::Suggested);
    assert_eq!(held.reason.as_deref(), Some("paused"));
    assert_eq!(
        events_of(&f, "c_held_0001"),
        [("cmd.decided".to_string(), "suggested".to_string())]
    );
    // A second one that nobody touches during the pause.
    put(
        &f.store,
        Origin::rule("r1"),
        act("c_held_0002", Decided::Approved, T0).reason("auto by rule"),
    );
    // A repeat of the id returns the stored row: still suggested.
    match submit(
        &f.store,
        Origin::owner(),
        act("c_held_0001", Decided::Approved, T0),
    )
    .unwrap()
    {
        Submitted::Repeat(c) => assert_eq!(c.status, CommandStatus::Suggested),
        Submitted::New(c) => panic!("{c:?}"),
    }
    assert!(matches!(
        go(&f.store, "c_held_0001"),
        Intent::NotStarted(ref c) if c.status == CommandStatus::Suggested
    ));
    // What the pause does not touch: decisions other than "approved", and
    // commands that are not acts.
    assert_eq!(
        put(
            &f.store,
            Origin::owner(),
            act("c_held_0003", Decided::Refused, T0).reason("level_off"),
        )
        .reason
        .as_deref(),
        Some("level_off")
    );
    assert_eq!(
        put(
            &f.store,
            Origin::owner(),
            NewCommand::new("c_record_01", CommandKind::MessagePost, Decided::Done),
        )
        .status,
        CommandStatus::Done
    );

    // Resuming approves nothing: neither command starts.
    pause(false);
    for id in ["c_held_0001", "c_held_0002"] {
        assert_eq!(status(&f.store, id), CommandStatus::Suggested, "{id}");
        assert!(
            matches!(go(&f.store, id), Intent::NotStarted(ref c) if c.status == CommandStatus::Suggested),
            "{id} started after the resume"
        );
        assert!(
            !events_of(&f, id).iter().any(|(k, _)| k == "cmd.started"),
            "{id}"
        );
    }
    // Only the owner's approval lets one run.
    assert_eq!(
        approve(&f.store, "c_held_0001").status,
        CommandStatus::Approved
    );
    assert!(matches!(go(&f.store, "c_held_0001"), Intent::Started(_)));

    // Order 2: stored approved, then paused, then resumed.
    put(
        &f.store,
        Origin::owner(),
        act("c_first_001", Decided::Approved, T0),
    );
    assert_eq!(status(&f.store, "c_first_001"), CommandStatus::Approved);
    pause(true);
    assert_eq!(status(&f.store, "c_first_001"), CommandStatus::Suggested);
    pause(false);
    assert_eq!(status(&f.store, "c_first_001"), CommandStatus::Suggested);
    assert!(matches!(
        go(&f.store, "c_first_001"),
        Intent::NotStarted(ref c) if c.status == CommandStatus::Suggested
    ));
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn an_approved_command_past_its_expiry_is_not_handed_back_at_open() {
    // data.md section 7: at startup "every unexpired `approved` row is
    // handed back to the executor". An expired one never runs (rule 3).
    let mut f = fixture();
    put(
        &f.store,
        Origin::owner(),
        act("c_soon_0001", Decided::Approved, T0).expires_at(T0 + 60_000),
    );
    put(
        &f.store,
        Origin::owner(),
        act("c_later_001", Decided::Approved, T0),
    );
    // herdd is down for two minutes.
    f.clock.advance(120_000);
    f.reopen();
    let handed: Vec<&str> = f.report.approved.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(handed, ["c_later_001"]);
    // Exactly at its expiry a command has expired too.
    f.clock.set(T0 + 3_600_000);
    f.reopen();
    assert!(f.report.approved.is_empty(), "{:?}", f.report.approved);
    // The expired ones did not run and cannot.
    assert!(matches!(
        go(&f.store, "c_soon_0001"),
        Intent::NotStarted(ref c) if c.status == CommandStatus::Expired
    ));
}

#[test]
fn a_decision_made_again_is_stored_with_the_command() {
    // data.md section 7: `cmd.approve` and the intent transaction both run
    // the full decide(). The row then says what the latest decision was.
    let f = fixture();
    let mut cmd = act("c_again_001", Decided::Suggested, T0).level(Level::Suggest);
    cmd.trace = Some(json!({"rule": "default", "level": "suggest"}));
    let stored = put(&f.store, Origin::rule("r1"), cmd);
    assert_eq!(stored.level.as_deref(), Some("suggest"));

    let approved = f
        .store
        .write(Origin::owner(), |tx| {
            tx.approve_command(
                "c_again_001",
                Redecision::new(Level::Click, json!({"level": "click", "by": "owner"})),
            )
        })
        .wait()
        .unwrap();
    assert_eq!(approved.status, CommandStatus::Approved);
    assert_eq!(approved.level.as_deref(), Some("click"));
    assert_eq!(
        approved.trace.as_ref().unwrap().to_value(),
        json!({"by": "owner", "level": "click"})
    );
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "cmd.approved");
    assert_eq!(e.payload.to_value()["level"], json!("click"));

    // At intent decide() gives less than click: back, with that decision.
    let out = f
        .store
        .record_intent("c_again_001", |_, _| {
            Ok(IntentCheck::BackToSuggested {
                reason: "level suggest".into(),
                again: Redecision::new(Level::Suggest, json!({"grant": "ended"})),
            })
        })
        .wait()
        .unwrap();
    let back = match out {
        Intent::NotStarted(c) => c,
        Intent::Started(_) => panic!("must not start"),
    };
    assert_eq!(back.status, CommandStatus::Suggested);
    assert_eq!(back.level.as_deref(), Some("suggest"));
    assert_eq!(
        back.trace.as_ref().unwrap().to_value(),
        json!({"grant": "ended"})
    );
    let e = f.all_events().pop().unwrap();
    assert_eq!(
        (e.kind.as_str(), &e.payload.to_value()["level"]),
        ("cmd.decided", &json!("suggest"))
    );

    // Nothing new to say: level and trace stay.
    let kept = approve(&f.store, "c_again_001");
    assert_eq!(kept.level.as_deref(), Some("suggest"));
    assert_eq!(
        kept.trace.as_ref().unwrap().to_value(),
        json!({"grant": "ended"})
    );
}

fn approver(store: &Store, id: &str) -> Option<String> {
    let id = id.to_string();
    store
        .read(move |v| v.command(&id))
        .wait()
        .unwrap()
        .unwrap()
        .approved_by
}

#[test]
fn who_approved_a_command_is_stored_with_it() {
    // data.md section 3, `commands.approved_by`: the owner on the board, or herd by itself
    // at level `auto`. The intent check tells the two apart by this column, so it must say
    // who made the approval that stands, and nothing once that approval is taken back.
    let f = fixture();
    // Stored approved: by whoever sent it. Only the owner on the web is the owner's click.
    for (id, origin, want) in [
        ("c_who_herdd", Origin::herdd(), "herd"),
        ("c_who_rule1", Origin::rule("r1"), "herd"),
        ("c_who_local", Origin::local(Channel::Socket), "herd"),
        (
            "c_who_sess1",
            Origin::session("s_x", Channel::Socket),
            "herd",
        ),
        ("c_who_owner", Origin::owner(), "owner"),
    ] {
        let c = put(
            &f.store,
            origin,
            act(id, Decided::Approved, T0).level(Level::Auto),
        );
        assert_eq!(c.approved_by.as_deref(), Some(want), "{id}");
        assert_eq!(c.approver().map(|a| a.as_str()), Some(want), "{id}");
    }
    // Stored suggested: nobody approved it yet.
    let c = put(
        &f.store,
        Origin::herdd(),
        act("c_who_card1", Decided::Suggested, T0),
    );
    assert_eq!(c.approved_by, None);
    // The owner's click, also at a level where herd would have run it.
    let c = f
        .store
        .write(Origin::owner(), |tx| {
            tx.approve_command("c_who_card1", Redecision::new(Level::Auto, json!([])))
        })
        .wait()
        .unwrap();
    assert_eq!(
        (c.level.as_deref(), c.approved_by.as_deref()),
        (Some("auto"), Some("owner"))
    );
    // Sent back at intent: the approval is gone, and so is its approver.
    let back = |id: &'static str| {
        let out = f
            .store
            .record_intent(id, |_, _| {
                Ok(IntentCheck::BackToSuggested {
                    reason: "its level fell".into(),
                    again: Redecision::new(Level::Click, json!([])),
                })
            })
            .wait()
            .unwrap();
        match out {
            Intent::NotStarted(c) => c,
            Intent::Started(_) => panic!("must not start"),
        }
    };
    for id in ["c_who_card1", "c_who_herdd"] {
        let c = back(id);
        assert_eq!(
            (c.status, c.approved_by.as_deref()),
            (CommandStatus::Suggested, None),
            "{id}"
        );
    }
    // What herd had approved is the owner's once the owner approves it.
    assert_eq!(
        approve(&f.store, "c_who_herdd").approved_by.as_deref(),
        Some("owner")
    );
    // Pause takes every approval back, whoever made it.
    f.store
        .write(Origin::owner(), |tx| tx.set_pause(true, None))
        .wait()
        .unwrap();
    for id in ["c_who_herdd", "c_who_rule1", "c_who_owner"] {
        assert_eq!(status(&f.store, id), CommandStatus::Suggested, "{id}");
        assert_eq!(approver(&f.store, id), None, "{id}");
    }
    f.store
        .write(Origin::owner(), |tx| tx.set_pause(false, None))
        .wait()
        .unwrap();
    // Once it runs and ends, the row keeps who approved it.
    approve(&f.store, "c_who_rule1");
    let Intent::Started(run) = go(&f.store, "c_who_rule1") else {
        panic!("must start");
    };
    assert_eq!(approver(&f.store, "c_who_rule1").as_deref(), Some("owner"));
    f.store
        .finish(run, Outcome::Done { result: None })
        .wait()
        .unwrap();
    assert_eq!(approver(&f.store, "c_who_rule1").as_deref(), Some("owner"));
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn an_ack_waits_for_the_owner_without_an_expiry_and_other_loosenings_do_not() {
    // data.md section 3 (`commands.expires_at`): an `ack` herdd files waits
    // until approved or dismissed; every act and every other loosening stored suggested
    // still needs an expiry.
    let f = fixture();
    let ack = NewCommand::new("c_ack_files_01", CommandKind::Ack, Decided::Suggested)
        .params(json!({"files": [{"file": "profile.toml", "content_hash": "sha256:00"}]}));
    let stored = put(&f.store, Origin::herdd(), ack);
    assert_eq!(
        (stored.status, stored.expires_at),
        (CommandStatus::Suggested, None)
    );
    assert_eq!(f.kinds().last().unwrap(), "cmd.decided");
    // The sweep never ends it: no expiry.
    f.clock.advance(365 * 24 * 3_600_000);
    let expired = f
        .store
        .write(Origin::herdd(), |tx| tx.expire_commands())
        .wait()
        .unwrap();
    assert!(expired.is_empty());
    // The owner approves it: applied (done) in the approving transaction.
    let done = f
        .store
        .write(Origin::owner(), |tx| {
            tx.approve_command("c_ack_files_01", Redecision::keep())
        })
        .wait()
        .unwrap();
    assert_eq!(done.status, CommandStatus::Done);
    // Every other loosening stored suggested still needs one …
    for (id, kind) in [
        ("c_resume_0001", CommandKind::PolicyResume),
        ("c_grant_00001", CommandKind::GrantCreate),
    ] {
        assert_eq!(kind.class(), CommandClass::Loosen);
        let err = submit(
            &f.store,
            Origin::local(Channel::Socket),
            NewCommand::new(id, kind, Decided::Suggested),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                Error::Invalid {
                    what: "expires_at",
                    ..
                }
            ),
            "{kind}: {err}"
        );
    }
    // … and so does every act, also one stored suggested.
    let mut no_expiry = act("c_act_noexp_1", Decided::Suggested, T0);
    no_expiry.expires_at = None;
    assert!(submit(&f.store, Origin::herdd(), no_expiry).is_err());
}

#[test]
fn a_start_is_in_flight_while_its_command_is_approved_or_running() {
    // submit_command stores the subject's session, and the
    // observer asks whether that session's start is approved or running.
    let f = fixture();
    let sid = "s_01JFLIGHT00000000000000000";
    let other = "s_01JOTHER000000000000000000";
    let in_flight = |id: &'static str| f.store.read(move |v| v.start_in_flight(id)).wait().unwrap();
    let start = |id: &str, decided: Decided, session: &str| {
        NewCommand::new(id, CommandKind::SessionStart, decided)
            .params(json!({"role": "worker"}))
            .subject(Subject::session(session))
            .expires_at(f.clock.now_ms() + 600_000)
            .level(Level::Click)
    };
    assert!(!in_flight(sid));
    // suggested: not yet in flight; the subject's session is stored on the row.
    let c = put(
        &f.store,
        Origin::local(Channel::Socket),
        start("c_start_00001", Decided::Suggested, sid),
    );
    assert_eq!(c.session_id.as_deref(), Some(sid));
    assert!(!in_flight(sid));
    // approved: in flight, for that session only.
    f.store
        .write(Origin::owner(), |tx| {
            tx.approve_command("c_start_00001", Redecision::keep())
        })
        .wait()
        .unwrap();
    assert!(in_flight(sid));
    assert!(!in_flight(other));
    // running: still in flight.
    let run = match f
        .store
        .record_intent("c_start_00001", |_, _| Ok(IntentCheck::Go))
        .wait()
        .unwrap()
    {
        Intent::Started(run) => run,
        other => panic!("{other:?}"),
    };
    assert!(in_flight(sid));
    // finished: no longer.
    f.store
        .finish(
            run,
            Outcome::Failed {
                reason: "start_failed".into(),
                result: None,
            },
        )
        .wait()
        .unwrap();
    assert!(!in_flight(sid));
    // Another kind approved for the session is no start in flight.
    let mut close = act("c_close_00001", Decided::Approved, f.clock.now_ms());
    close.kind = CommandKind::SessionClose;
    close.subject = Subject::session(sid);
    put(&f.store, Origin::herdd(), close);
    assert!(!in_flight(sid));
    // An approved start that expired is not in flight once the sweep ended it.
    put(
        &f.store,
        Origin::herdd(),
        start("c_start_00002", Decided::Approved, sid),
    );
    assert!(in_flight(sid));
    f.clock.advance(600_001);
    f.store
        .write(Origin::herdd(), |tx| tx.expire_commands())
        .wait()
        .unwrap();
    assert!(!in_flight(sid));
    // A `dispatch.next` runs as the start of its item's worker: approved, its session's
    // start is in flight as well.
    let mut dispatch = act("c_dispatch_0001", Decided::Approved, f.clock.now_ms());
    dispatch.kind = CommandKind::DispatchNext;
    dispatch.subject = Subject::session(other);
    put(&f.store, Origin::herdd(), dispatch);
    assert!(in_flight(other));
    assert!(!in_flight(sid));
}

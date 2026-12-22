//! Facts, incidents, grants, policy values and counters (data.md section 6
//! and the policy tables).

mod common;

use common::*;
use herd_store::model::*;
use herd_store::Error;
use serde_json::json;

const PR: &str = "pr:example-org/app#12";

fn snapshot(checks: &str) -> serde_json::Value {
    json!({"state": "open", "head": "9f2c1ab", "checks": {"state": checks, "failed": []}})
}

#[test]
fn an_unchanged_snapshot_moves_only_fetched_at_and_appends_nothing() {
    let f = fixture();
    let put = |snap: serde_json::Value, head: &'static str| {
        f.clock.advance(1_000);
        f.store
            .write(Origin::herdd(), move |tx| {
                tx.put_fact(
                    FactSource::Forge,
                    PR,
                    head,
                    &snap,
                    EventDraft::new(EventKind::FactChanged),
                )
            })
            .wait()
            .unwrap()
    };
    // New: stored, with its event.
    match put(snapshot("pending"), "9f2c1ab") {
        FactOutcome::Changed {
            previous: None,
            seq,
        } => assert_eq!(seq, f.store.head().seq),
        other => panic!("{other:?}"),
    }
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "fact.changed");
    assert_eq!(
        e.payload.to_value(),
        json!({"source": "forge", "subject": PR, "head": "9f2c1ab"})
    );

    // Unchanged (keys in another order are the same snapshot).
    let head = f.store.head();
    let same =
        json!({"checks": {"failed": [], "state": "pending"}, "head": "9f2c1ab", "state": "open"});
    assert_eq!(put(same, "9f2c1ab"), FactOutcome::Unchanged);
    assert_eq!(f.store.head(), head);
    let fact = f
        .store
        .read(|v| v.fact(FactSource::Forge, PR))
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!(fact.fetched_at, T0 + 2_000);

    // Changed: the previous snapshot comes back for the diff.
    match put(snapshot("failure"), "9f2c1ab") {
        FactOutcome::Changed {
            previous: Some(prev),
            ..
        } => {
            assert_eq!(
                prev.snapshot.to_value()["checks"]["state"],
                json!("pending")
            );
            assert_eq!(prev.fetched_at, T0 + 2_000);
        }
        other => panic!("{other:?}"),
    }
    // A new head alone is a change too.
    assert!(matches!(
        put(snapshot("failure"), "aaaaaaa"),
        FactOutcome::Changed { .. }
    ));
    assert_eq!(f.store.head().seq, head.seq + 2);
}

#[test]
fn an_incident_opens_at_most_once_ever_and_the_signal_fires_once() {
    let f = fixture();
    f.seed();
    let open = |head: &'static str| {
        f.store
            .write(Origin::herdd(), move |tx| {
                tx.open_incident(
                    IncidentKind::PrCiFailed,
                    PR,
                    head,
                    Subject::none().with_item("demo/pr"),
                    IncidentSource::Herd,
                )
            })
            .wait()
            .unwrap()
    };
    let before = f.store.head().seq;
    let inc = open("9f2c1ab").expect("opens the first time");
    assert_eq!(
        (inc.kind.as_str(), inc.subject.as_str(), inc.head.as_str()),
        ("pr.ci_failed", PR, "9f2c1ab")
    );
    assert_eq!(inc.opened_seq, before + 1);
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "signal.pr.ci_failed");
    assert_eq!(e.seq, inc.opened_seq);
    assert_eq!(
        e.payload.to_value(),
        json!({"incident": inc.id, "subject": PR, "head": "9f2c1ab", "source": "herd"})
    );
    assert!(inc.source_is(IncidentSource::Herd));
    assert_eq!(e.item_id.as_deref(), Some("demo/pr"));

    // Again, same tuple: no row, no signal. Even after it was closed.
    assert!(open("9f2c1ab").is_none());
    assert_eq!(f.store.head().seq, before + 1);
    let id = inc.id;
    assert!(f
        .store
        .write(Origin::herdd(), move |tx| tx.close_incident(id))
        .wait()
        .unwrap());
    let closed = f
        .store
        .read(move |v| v.incident(id))
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!(closed.closed_seq, Some(before + 2));
    assert_eq!(f.kinds().last().unwrap(), "signal.closed");
    assert!(!f
        .store
        .write(Origin::herdd(), move |tx| tx.close_incident(id))
        .wait()
        .unwrap());
    assert!(open("9f2c1ab").is_none());
    assert_eq!(f.store.head().seq, before + 2);

    // A new head is a new incident.
    let second = open("bbbbbbb").unwrap();
    assert_ne!(second.id, inc.id);
    let open_now = f.store.read(|v| v.open_incidents()).wait().unwrap();
    assert_eq!(open_now.len(), 1);
    assert_eq!(
        f.store
            .read(|v| v.incidents_of(Some("demo/pr"), None))
            .wait()
            .unwrap()
            .len(),
        2
    );
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn grants_live_until_expired_or_revoked() {
    let f = fixture();
    let grant = |id: &'static str, expires: Ms| NewGrant {
        id: id.into(),
        origin: GrantOrigin::Away,
        plan_id: None,
        repo: None,
        kinds: vec![CommandKind::NudgeCi, CommandKind::SessionWake],
        level: Level::Auto,
        expires_at: expires,
    };
    let g1 = grant("g_away_0001", T0 + 3_600_000);
    let g = f
        .store
        .write(Origin::owner(), move |tx| tx.create_grant(g1))
        .wait()
        .unwrap();
    assert_eq!(g.kinds.to_value(), json!(["nudge.ci", "session.wake"]));
    assert_eq!((g.origin.as_str(), g.level.as_str()), ("away", "auto"));
    let kinds = f.kinds();
    assert_eq!(
        &kinds[kinds.len() - 2..],
        ["grant.created", "policy.loosened"]
    );
    // The row points at its event.
    let ev = f
        .all_events()
        .into_iter()
        .find(|e| e.seq == g.cause_seq)
        .unwrap();
    assert_eq!(ev.kind, "grant.created");
    assert_eq!(
        (ev.actor_kind.as_str(), ev.channel.as_str()),
        ("owner", "web")
    );

    let g2 = grant("g_away_0002", T0 + 60_000);
    f.store
        .write(Origin::owner(), move |tx| tx.create_grant(g2))
        .wait()
        .unwrap();
    let live = |now: Ms| {
        f.store
            .read(move |v| v.live_grants(now))
            .wait()
            .unwrap()
            .into_iter()
            .map(|g| g.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(live(T0), ["g_away_0001", "g_away_0002"]);
    assert_eq!(
        live(T0 + 60_000),
        ["g_away_0001"],
        "expired exactly at expires_at"
    );
    assert!(f
        .store
        .write(Origin::local(Channel::Socket), |tx| tx
            .revoke_grant("g_away_0001"))
        .wait()
        .unwrap());
    assert!(live(T0).iter().all(|id| id != "g_away_0001"));
    let kinds = f.kinds();
    assert_eq!(
        &kinds[kinds.len() - 2..],
        ["grant.ended", "policy.tightened"]
    );
    assert!(!f
        .store
        .write(Origin::owner(), |tx| tx.revoke_grant("g_away_0001"))
        .wait()
        .unwrap());

    // What a grant cannot be.
    let mut bad = grant("g_bad_00001", T0 + 1);
    bad.level = Level::Suggest;
    assert!(matches!(
        f.store
            .write(Origin::owner(), move |tx| tx.create_grant(bad))
            .wait(),
        Err(Error::Invalid {
            what: "grant level",
            ..
        })
    ));
    let mut bad = grant("g_bad_00002", T0 + 1);
    bad.kinds = vec![CommandKind::ItemDone];
    assert!(matches!(
        f.store
            .write(Origin::owner(), move |tx| tx.create_grant(bad))
            .wait(),
        Err(Error::Invalid {
            what: "grant kind",
            ..
        })
    ));
    let bad = grant("g_bad_00003", T0);
    assert!(f
        .store
        .write(Origin::owner(), move |tx| tx.create_grant(bad))
        .wait()
        .is_err());
}

#[test]
fn a_policy_value_points_at_the_event_that_set_it() {
    let f = fixture();
    // The pause row exists from the first migration: not paused.
    let pause = f.store.read(|v| v.policy("pause")).wait().unwrap().unwrap();
    assert_eq!(
        (pause.value.as_str(), pause.set_at, pause.cause_seq),
        ("0", 0, 0)
    );
    let set = f
        .store
        .write(Origin::owner(), |tx| {
            tx.set_policy(
                "ack:rules.toml",
                "sha256:1f2e3d",
                EventDraft::new(EventKind::PolicyLoosened)
                    .field("what", "ack")
                    .field("detail", "rules.toml"),
            )
        })
        .wait()
        .unwrap();
    assert_eq!(set.cause_seq, f.store.head().seq);
    let all = f.store.read(|v| v.policies()).wait().unwrap();
    assert_eq!(
        all.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(),
        ["ack:rules.toml", "pause"]
    );
    // The pause is not set this way.
    let err = f
        .store
        .write(Origin::owner(), |tx| {
            tx.set_policy("pause", "0", EventDraft::new(EventKind::PolicyLoosened))
        })
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Rule(_)));
}

#[test]
fn counters_count_per_window() {
    let f = fixture();
    let bump = |name: &'static str, window: Ms| {
        f.store
            .write(Origin::herdd(), move |tx| {
                let n = tx.count(name, window)?;
                tx.append_event(EventDraft::new(EventKind::NoticeRaised).field("kind", "counted"))?;
                Ok::<_, Error>(n)
            })
            .wait()
            .unwrap()
    };
    assert_eq!(bump("acts:nudge.ci", 3_600_000), 1);
    assert_eq!(bump("acts:nudge.ci", 3_600_000), 2);
    assert_eq!(
        bump("acts:nudge.ci", 7_200_000),
        1,
        "a new hour starts at one"
    );
    assert_eq!(bump("approvals:nudge.ci", 0), 1);
    assert_eq!(
        f.store
            .read(|v| v.counter("acts:nudge.ci", 3_600_000))
            .wait()
            .unwrap(),
        2
    );
    assert_eq!(f.store.read(|v| v.counter("never", 0)).wait().unwrap(), 0);
    // Over all its windows, and no other counter's.
    assert_eq!(
        f.store
            .read(|v| v.counter_sum("acts:nudge.ci"))
            .wait()
            .unwrap(),
        3
    );
    assert_eq!(f.store.read(|v| v.counter_sum("never")).wait().unwrap(), 0);
}

/// Opens `session.blocked` for a session with a source; the incident (or None) and the
/// events appended.
fn blocked(
    f: &Fixture,
    session: &str,
    head: &str,
    source: IncidentSource,
) -> (Option<Incident>, Vec<Event>) {
    let before = f.store.head();
    let (sid, head) = (session.to_string(), head.to_string());
    let inc = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.open_incident(
                IncidentKind::SessionBlocked,
                &format!("session:{sid}"),
                &head,
                Subject::none(),
                source,
            )
        })
        .wait()
        .unwrap();
    let events = f
        .store
        .events(EventQuery::after(before))
        .wait()
        .unwrap()
        .events;
    (inc, events)
}

fn open_blocked(f: &Fixture, session: &str) -> Option<Incident> {
    let sid = session.to_string();
    f.store.read(move |v| v.open_blocked(&sid)).wait().unwrap()
}

fn worker(f: &Fixture, item: &str) -> String {
    let mut s = NewSession::new("claude", Some(Role::Worker));
    s.plan_id = Some("demo".into());
    s.item_id = Some(item.into());
    f.store
        .write(Origin::herdd(), move |tx| tx.create_session(s))
        .wait()
        .unwrap()
        .id
}

#[test]
fn an_incident_records_its_source_and_a_report_takes_over_what_herdr_opened() {
    use IncidentSource::*;
    let f = fixture();
    f.seed();

    // herdr alone: opened, source herdr, one signal carrying it, with the session's plan
    // and item.
    let s1 = worker(&f, "demo/a");
    let (inc, ev) = blocked(&f, &s1, "100", Herdr);
    let inc = inc.expect("opened");
    assert!(inc.source_is(Herdr));
    assert_eq!(inc.subject, format!("session:{s1}"));
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].kind, "signal.session.blocked");
    assert_eq!(ev[0].payload.to_value()["source"], json!("herdr"));
    assert_eq!(
        (
            ev[0].session_id.as_deref(),
            ev[0].plan_id.as_deref(),
            ev[0].item_id.as_deref()
        ),
        (Some(s1.as_str()), Some("demo"), Some("demo/a"))
    );
    assert_eq!(open_blocked(&f, &s1).map(|i| i.id), Some(inc.id));
    // herdr again while it is open (another head): nothing.
    let (again, ev) = blocked(&f, &s1, "101", Herdr);
    assert!(again.is_none() && ev.is_empty());

    // herdr then report: one incident, its source now report, no second event.
    let (taken, ev) = blocked(&f, &s1, "102", Report);
    let taken = taken.expect("the open one comes back");
    assert_eq!(taken.id, inc.id);
    assert!(taken.source_is(Report));
    assert!(ev.is_empty(), "a take-over writes no event: {ev:?}");
    assert!(open_blocked(&f, &s1).unwrap().source_is(Report));
    // A report while a report one is open: nothing either.
    let (none, ev) = blocked(&f, &s1, "103", Report);
    assert!(none.is_none() && ev.is_empty());
    let all_blocked = f
        .store
        .read({
            let s1 = s1.clone();
            move |v| v.incidents_of(None, Some(&s1))
        })
        .wait()
        .unwrap();
    assert_eq!(all_blocked.len(), 1, "one incident");

    // report then herdr: herdr writes nothing and the source stays report.
    let s2 = worker(&f, "demo/pr");
    let (inc2, ev) = blocked(&f, &s2, "200", Report);
    let inc2 = inc2.expect("opened");
    assert!(inc2.source_is(Report));
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].payload.to_value()["source"], json!("report"));
    let (none, ev) = blocked(&f, &s2, "201", Herdr);
    assert!(none.is_none() && ev.is_empty());
    assert!(open_blocked(&f, &s2).unwrap().source_is(Report));

    // Closed, a new episode opens again; open_blocked follows.
    let id = inc2.id;
    f.store
        .write(Origin::herdd(), move |tx| tx.close_incident(id))
        .wait()
        .unwrap();
    assert!(open_blocked(&f, &s2).is_none());
    let closed = f.all_events().pop().unwrap();
    assert_eq!(
        (closed.kind.as_str(), closed.plan_id.as_deref()),
        ("signal.closed", Some("demo"))
    );
    let (inc3, _) = blocked(&f, &s2, "202", Herdr);
    assert!(inc3.unwrap().source_is(Herdr));

    // A session signal names its session in its subject.
    let err = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.open_incident(
                IncidentKind::SessionBlocked,
                "item:demo/a",
                "1",
                Subject::none(),
                Herdr,
            )
        })
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Invalid { .. }), "{err}");
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn the_incident_source_column_comes_with_a_migration_and_a_backup() {
    // Every migration after the first on a database of version 1: backed up first, then
    // the columns added; incidents opened before it read `herd`, and a session from before
    // has no completion counter and no finished turn.
    let mut f = fixture();
    f.seed();
    f.store
        .write(Origin::herdd(), |tx| {
            tx.open_incident(
                IncidentKind::PrConflict,
                PR,
                "h1",
                Subject::none().with_item("demo/pr"),
                IncidentSource::Herd,
            )
        })
        .wait()
        .unwrap();
    // A live worker that finished a turn: what the newer columns hold is dropped below.
    let worker = f
        .store
        .write(Origin::herdd(), |tx| {
            let s = tx.create_session(NewSession::new("claude", Some(Role::Worker)))?;
            tx.bind_session(&s.id, "t1", "w1:p1", false)?;
            tx.note_completion(&s.id, 7, true)
        })
        .wait()
        .unwrap();
    assert_eq!(worker.completion_seq, Some(7));
    f.store.clone().close();
    {
        // The same database as a build of schema version 1 left it.
        let c = rusqlite::Connection::open(db_path(f.dir.path())).unwrap();
        c.execute_batch(
            "ALTER TABLE incidents DROP COLUMN source; \
             ALTER TABLE sessions DROP COLUMN harness_version; \
             ALTER TABLE sessions DROP COLUMN completion_seq; \
             ALTER TABLE sessions DROP COLUMN last_turn_done_at; \
             ALTER TABLE grants DROP COLUMN lane; ALTER TABLE grants DROP COLUMN light; \
             DROP TABLE lit_holds; \
             ALTER TABLE commands DROP COLUMN approved_by; \
             DROP TABLE ledger; DROP TABLE ledger_reads; DROP TABLE lane_spend; \
             DROP INDEX commands_by_session; PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    f.reopen();
    assert_eq!(
        (f.report.migrated.from, f.report.migrated.to),
        (1, herd_store::SCHEMA_VERSION)
    );
    let backup = f
        .report
        .migrated
        .backup
        .clone()
        .expect("a backup before migrating");
    assert!(
        backup.ends_with(format!(
            "herd.db.v1-to-v{}.backup",
            herd_store::SCHEMA_VERSION
        )),
        "{backup:?}"
    );
    assert!(backup.exists());
    let open = f.store.read(|v| v.open_incidents()).wait().unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].source, "herd");
    // The session from before reads as never read: its first reading tells nothing.
    let id = worker.id.clone();
    let s = f
        .store
        .read(move |v| v.session(&id))
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!((s.completion_seq, s.last_turn_done_at), (None, None));
    assert_eq!(s.state, SessionState::Live);
    assert!(f.store.verify().wait().unwrap().is_empty());
}

/// What a database of an older build lacks, as SQL that takes it out again: the columns of
/// migration 0005, the columns and the table of migration 0006, the column of 0007 and the
/// tables of 0008.
const UNDO_0005: &str = "ALTER TABLE sessions DROP COLUMN completion_seq; \
                         ALTER TABLE sessions DROP COLUMN last_turn_done_at;";
const UNDO_0006: &str = "ALTER TABLE grants DROP COLUMN lane; \
                         ALTER TABLE grants DROP COLUMN light; DROP TABLE lit_holds;";
const UNDO_0007: &str = "ALTER TABLE commands DROP COLUMN approved_by;";
const UNDO_0008: &str = "DROP TABLE ledger; DROP TABLE ledger_reads; DROP TABLE lane_spend;";

#[test]
fn a_database_of_an_older_version_gets_the_migrations_it_lacks_in_order() {
    // Migrations 0005 (a session's completion counter) and 0006 (the lane of a grant, the
    // holds of a forced Lit) were written side by side. A database of version 4 must get
    // both, 0005 first; one of version 5 already has 0005 and must get 0006 alone, which
    // fails on a duplicate column if 0005 runs again or the two change places. Migration
    // 0007 (who approved a command) comes after both, and alone for a database of version 6;
    // 0008 (the cost ledger) comes last, alone for a database of version 7.
    for (from, undo) in [
        (
            4,
            format!("{UNDO_0005} {UNDO_0006} {UNDO_0007} {UNDO_0008}"),
        ),
        (5, format!("{UNDO_0006} {UNDO_0007} {UNDO_0008}")),
        (6, format!("{UNDO_0007} {UNDO_0008}")),
        (7, UNDO_0008.to_string()),
    ] {
        let mut f = fixture();
        f.seed();
        // A command herd approved before the column was there.
        f.store
            .write(Origin::herdd(), |tx| {
                let old = NewCommand::new("c_before_07", CommandKind::NudgeCi, Decided::Approved)
                    .params(json!({"session": "s_x"}))
                    .expires_at(T0 + 3_600_000)
                    .level(Level::Auto);
                tx.submit_command(old).map(drop)
            })
            .wait()
            .unwrap();
        let worker = f
            .store
            .write(Origin::herdd(), |tx| {
                let s = tx.create_session(NewSession::new("claude", Some(Role::Worker)))?;
                tx.bind_session(&s.id, "t1", "w1:p1", false)
            })
            .wait()
            .unwrap();
        f.store.clone().close();
        {
            let c = rusqlite::Connection::open(db_path(f.dir.path())).unwrap();
            c.execute_batch(&format!("{undo} PRAGMA user_version = {from};"))
                .unwrap();
        }
        f.reopen();
        assert_eq!(
            (f.report.migrated.from, f.report.migrated.to),
            (from, herd_store::SCHEMA_VERSION),
            "from version {from}"
        );
        assert_eq!(herd_store::SCHEMA_VERSION, 8);
        let backup = f.report.migrated.backup.clone().expect("a backup first");
        assert!(
            backup.ends_with(format!("herd.db.v{from}-to-v8.backup")),
            "{backup:?}"
        );
        // A command from before 0007 has no approver on record: it is still approved and is
        // handed back to the executor, whose check before acting counts it as herd's own. A
        // database of version 7 had the column already.
        let old = f
            .store
            .read(|v| v.command("c_before_07"))
            .wait()
            .unwrap()
            .unwrap();
        let had = (from >= 7).then(|| "herd".to_string());
        assert_eq!(
            (old.status, old.approved_by.clone()),
            (CommandStatus::Approved, had),
            "from version {from}"
        );
        if from < 7 {
            assert_eq!(old.approver(), None, "from version {from}");
        }
        assert!(f.report.approved.iter().any(|c| c.id == "c_before_07"));
        // A command approved now has one.
        let new = f
            .store
            .write(Origin::owner(), |tx| {
                let new = NewCommand::new("c_after_007", CommandKind::NudgeCi, Decided::Approved)
                    .params(json!({"session": "s_x"}))
                    .expires_at(T0 + 3_600_000)
                    .level(Level::Click);
                tx.submit_command(new)
            })
            .wait()
            .unwrap();
        assert_eq!(
            new.command().approved_by.as_deref(),
            Some("owner"),
            "from version {from}"
        );
        // What each migration added is there and takes a write.
        let id = worker.id.clone();
        let s = f
            .store
            .write(Origin::herdd(), move |tx| tx.note_completion(&id, 3, true))
            .wait()
            .unwrap();
        assert_eq!(s.completion_seq, Some(3), "from version {from}");
        let g = f
            .store
            .write(Origin::owner(), |tx| {
                let switch = NewGrant {
                    id: "g_lane_0001".into(),
                    origin: GrantOrigin::Lane,
                    plan_id: None,
                    repo: None,
                    kinds: vec![CommandKind::NudgeContinue],
                    level: Level::Auto,
                    expires_at: T0 + 3_600_000,
                };
                tx.create_lane_grant(switch, "docs", herd_protocol::Light::Dark)
            })
            .wait()
            .unwrap();
        assert_eq!(g.lane.as_deref(), Some("docs"), "from version {from}");
        f.store
            .write(Origin::herdd(), |tx| {
                tx.hold_lit(
                    "demo/a",
                    HoldSource::Force,
                    &Origin::owner().actor,
                    "a look",
                )
                .map(drop)
            })
            .wait()
            .unwrap();
        let holds = f.store.read(|v| v.lit_holds("demo/a")).wait().unwrap();
        assert_eq!(holds.len(), 1, "from version {from}");
        let sid = worker.id.clone();
        f.store
            .write(Origin::herdd(), move |tx| {
                let read = LedgerRead {
                    session_id: sid.clone(),
                    status: "ok".into(),
                    why: None,
                    files: Json::parse("[]")?,
                    read_at: T0,
                };
                let row = LedgerRow {
                    session_id: sid.clone(),
                    day: 0,
                    model: "example-model".into(),
                    input: 1,
                    output: 2,
                    cache_read: 3,
                    cache_write: 4,
                };
                tx.put_ledger(&read, Some(&[row]))
            })
            .wait()
            .unwrap();
        let rows = f.store.read(|v| v.ledger()).wait().unwrap();
        assert_eq!(rows.len(), 1, "from version {from}");
        assert!(f.store.verify().wait().unwrap().is_empty());
        // Opened again, nothing is left to migrate: each migration ran once.
        f.reopen();
        assert_eq!((f.report.migrated.from, f.report.migrated.to), (8, 8));
        assert_eq!(f.report.migrated.backup, None);
    }
}

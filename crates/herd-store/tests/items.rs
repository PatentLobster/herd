//! Work items: the state machine of data.md section 4, milestones,
//! dependencies, "startable", verdicts and reports.

mod common;

use common::*;
use herd_store::model::*;
use herd_store::{Error, Intent, IntentCheck, MilestoneOpts, Store};
use serde_json::json;

fn go(store: &Store, id: &'static str, to: ItemState) -> Result<Item, Error> {
    store
        .write(Origin::herdd(), move |tx| {
            tx.transition_item(id, to, "test", TransitionData::default())
        })
        .wait()
}

fn milestone(store: &Store, id: &'static str, m: Milestone) -> Result<Item, Error> {
    store
        .write(Origin::local(Channel::Socket), move |tx| {
            tx.item_milestone(id, m, MilestoneOpts::default())
        })
        .wait()
}

fn item(store: &Store, id: &'static str) -> Item {
    store.read(move |v| v.item(id)).wait().unwrap().unwrap()
}

#[test]
fn creating_items_validates_and_appends_item_created() {
    let f = fixture();
    f.seed();
    let created: Vec<Event> = f
        .all_events()
        .into_iter()
        .filter(|e| e.kind == "item.created")
        .collect();
    assert_eq!(created.len(), 2);
    assert_eq!(created[0].item_id.as_deref(), Some("demo/a"));
    assert_eq!(
        created[0].payload.to_value(),
        json!({"done_rule": "manual"})
    );
    let it = item(&f.store, "demo/pr");
    assert_eq!(
        (it.plan_id.as_str(), it.key.as_str(), it.state),
        ("demo", "pr", ItemState::Todo)
    );
    assert_eq!((it.created_at, it.updated_at), (T0, T0));

    let bad = |new: NewItem| {
        f.store
            .write(Origin::owner(), move |tx| tx.create_item(new))
            .wait()
            .unwrap_err()
    };
    // No such plan.
    assert_eq!(
        bad(NewItem::new("nope", "x", DoneRule::Manual)).wire_code(),
        "not_found"
    );
    // A key outside the pattern.
    assert_eq!(
        bad(NewItem::new("demo", "has space", DoneRule::Manual)).wire_code(),
        "bad_request"
    );
    // The same item twice.
    assert_eq!(
        bad(NewItem::new("demo", "a", DoneRule::Manual)).wire_code(),
        "precondition"
    );
    // The plan `adhoc` always exists.
    f.store
        .write(Origin::owner(), |tx| {
            tx.create_item(NewItem::new("adhoc", "app-12", DoneRule::Manual))
        })
        .wait()
        .unwrap();
}

#[test]
fn the_happy_path_and_what_each_transition_records() {
    let f = fixture();
    f.seed();
    f.clock.advance(10);
    let it = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.transition_item(
                "demo/a",
                ItemState::Running,
                "worker live",
                TransitionData {
                    base_sha: Some("abc123".into()),
                    ..Default::default()
                },
            )
        })
        .wait()
        .unwrap();
    assert_eq!(
        (it.state, it.started_at, it.base_sha.as_deref()),
        (ItemState::Running, Some(T0 + 10), Some("abc123"))
    );
    assert_eq!(
        milestone(&f.store, "demo/a", Milestone::Draft)
            .unwrap()
            .state,
        ItemState::Draft
    );
    assert_eq!(
        milestone(&f.store, "demo/a", Milestone::Ready)
            .unwrap()
            .state,
        ItemState::Ready
    );
    f.clock.advance(10);
    let done = f
        .store
        .write(Origin::owner(), |tx| {
            tx.transition_item(
                "demo/a",
                ItemState::Done,
                "item.done",
                TransitionData {
                    done_ref: Some("manual:ok".into()),
                    ..Default::default()
                },
            )
        })
        .wait()
        .unwrap();
    assert_eq!(
        (done.state, done.done_at, done.done_ref.as_deref()),
        (ItemState::Done, Some(T0 + 20), Some("manual:ok"))
    );
    // Reopen: back to todo, and what made it done is gone.
    let again = go(&f.store, "demo/a", ItemState::Todo).unwrap();
    assert_eq!(
        (again.state, again.done_at, again.done_ref),
        (ItemState::Todo, None, None)
    );
}

#[test]
fn every_transition_outside_the_table_is_refused_and_writes_nothing() {
    // Drive one item into each state, then try every target.
    use ItemState::*;
    let paths: &[(ItemState, &[ItemState])] = &[
        (Todo, &[]),
        (Running, &[Running]),
        (Draft, &[Running, Draft]),
        (Blocked, &[Running, Blocked]),
        (Ready, &[Running, Ready]),
        (Done, &[Done]),
        (Closed, &[Closed]),
    ];
    for (state, path) in paths {
        for to in ItemState::ALL {
            let f = fixture();
            f.seed();
            for step in *path {
                go(&f.store, "demo/a", *step).unwrap();
            }
            let before = item(&f.store, "demo/a");
            assert_eq!(before.state, *state);
            let head = f.store.head();
            let allowed = state.may_go(*to, before.blocked_from);
            let out = go(&f.store, "demo/a", *to);
            assert_eq!(out.is_ok(), allowed, "{state} -> {to}");
            if !allowed {
                assert!(matches!(
                    out,
                    Err(Error::Precondition {
                        reason: "state",
                        ..
                    })
                ));
                assert_eq!(item(&f.store, "demo/a"), before);
                assert_eq!(f.store.head(), head, "{state} -> {to} appended an event");
            } else {
                let e = f.all_events().pop().unwrap();
                assert_eq!(e.kind, "item.state");
                assert_eq!(e.payload.to_value()["from"], json!(state.as_str()));
                assert_eq!(e.payload.to_value()["to"], json!(to.as_str()));
            }
        }
    }
}

#[test]
fn blocked_remembers_where_it_came_from() {
    let f = fixture();
    f.seed();
    go(&f.store, "demo/a", ItemState::Running).unwrap();
    milestone(&f.store, "demo/a", Milestone::Draft).unwrap();
    let b = milestone(&f.store, "demo/a", Milestone::Blocked).unwrap();
    assert_eq!(
        (b.state, b.blocked_from),
        (ItemState::Blocked, Some(ItemState::Draft))
    );
    // Blocked twice is not a transition.
    assert!(milestone(&f.store, "demo/a", Milestone::Blocked).is_err());
    // It can only return to the state it left.
    assert!(go(&f.store, "demo/a", ItemState::Running).is_err());
    let u = milestone(&f.store, "demo/a", Milestone::Unblocked).unwrap();
    assert_eq!((u.state, u.blocked_from), (ItemState::Draft, None));
    assert!(milestone(&f.store, "demo/a", Milestone::Unblocked).is_err());

    // "Any later milestone" also unblocks: blocked (from running) + ready.
    go(&f.store, "demo/pr", ItemState::Running).unwrap();
    milestone(&f.store, "demo/pr", Milestone::Blocked).unwrap();
    let head = f.store.head();
    let r = milestone(&f.store, "demo/pr", Milestone::Ready).unwrap();
    assert_eq!((r.state, r.blocked_from), (ItemState::Ready, None));
    let page = f.store.events(EventQuery::after(head)).wait().unwrap();
    let seen: Vec<(String, serde_json::Value)> = page
        .events
        .iter()
        .map(|e| (e.kind.clone(), e.payload.to_value()["to"].clone()))
        .collect();
    assert_eq!(
        seen,
        [
            ("item.milestone".to_string(), json!(null)),
            ("item.state".to_string(), json!("running")),
            ("item.state".to_string(), json!("ready")),
        ]
    );
}

#[test]
fn a_milestone_that_fits_no_transition_writes_nothing() {
    let f = fixture();
    f.seed();
    let head = f.store.head();
    // todo: no milestone applies before a worker is live.
    for m in [
        Milestone::Draft,
        Milestone::Ready,
        Milestone::Blocked,
        Milestone::Unblocked,
    ] {
        let err = milestone(&f.store, "demo/a", m).unwrap_err();
        assert_eq!(err.wire_code(), "precondition", "{m}");
    }
    assert_eq!(f.store.head(), head);
    assert_eq!(
        milestone(&f.store, "nope/x", Milestone::Draft)
            .unwrap_err()
            .wire_code(),
        "not_found"
    );
}

#[test]
fn a_forced_milestone_is_recorded_as_forced() {
    let f = fixture();
    f.seed();
    go(&f.store, "demo/pr", ItemState::Running).unwrap();
    f.store
        .write(Origin::owner(), |tx| {
            tx.item_milestone(
                "demo/pr",
                Milestone::Ready,
                MilestoneOpts {
                    text: None,
                    forced: true,
                    reason: Some("checks are flaky".into()),
                },
            )
        })
        .wait()
        .unwrap();
    let e = f
        .all_events()
        .into_iter()
        .rfind(|e| e.kind == "item.milestone")
        .unwrap();
    assert_eq!(
        e.payload.to_value(),
        json!({"milestone": "ready", "forced": true, "reason": "checks are flaky"})
    );
}

#[test]
fn item_set_records_only_what_changed() {
    let f = fixture();
    f.seed();
    let head = f.store.head();
    let patch = || ItemPatch {
        title: Some("Add the widget".into()),
        ticket: Some(Some("ACME-123".into())),
        branch: Some(Some("user/acme-123-widget".into())),
        pr_number: Some(Some(12)),
        extra: json!({"harness": "codex", "gone": null})
            .as_object()
            .unwrap()
            .clone(),
        ..Default::default()
    };
    let p = patch();
    let it = f
        .store
        .write(Origin::owner(), move |tx| tx.set_item("demo/pr", p))
        .wait()
        .unwrap();
    assert_eq!(it.ticket.as_deref(), Some("ACME-123"));
    assert_eq!(it.extra.to_value(), json!({"harness": "codex"}));
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "item.changed");
    assert_eq!(
        e.payload.to_value(),
        json!({"set": {"title": "Add the widget", "ticket": "ACME-123",
                       "branch": "user/acme-123-widget", "pr": 12, "harness": "codex"}})
    );
    assert_eq!(f.store.head().seq, head.seq + 1);
    // The same patch again: nothing changed, nothing written.
    let p = patch();
    f.store
        .write(Origin::owner(), move |tx| tx.set_item("demo/pr", p))
        .wait()
        .unwrap();
    assert_eq!(f.store.head().seq, head.seq + 1);
    // Clearing a column and removing an extra key.
    let p = ItemPatch {
        ticket: Some(None),
        extra: json!({"harness": null}).as_object().unwrap().clone(),
        ..Default::default()
    };
    let it = f
        .store
        .write(Origin::owner(), move |tx| tx.set_item("demo/pr", p))
        .wait()
        .unwrap();
    assert_eq!((it.ticket, it.extra.as_str()), (None, "{}"));
    // The lookups that use these columns.
    let by_pr = f
        .store
        .read(|v| v.items_by_pr("example-org/app", 12))
        .wait()
        .unwrap();
    assert_eq!(by_pr.len(), 1);
}

#[test]
fn the_landed_commit_may_be_set_in_any_state_but_done_and_closed() {
    let f = fixture();
    f.seed();
    let set = |store: &Store| {
        store
            .write(Origin::local(Channel::Socket), |tx| {
                tx.set_item(
                    "demo/a",
                    ItemPatch {
                        land_sha: Some(Some("9f2c1ab".into())),
                        ..Default::default()
                    },
                )
            })
            .wait()
    };
    assert_eq!(set(&f.store).unwrap().land_sha.as_deref(), Some("9f2c1ab"));
    go(&f.store, "demo/a", ItemState::Closed).unwrap();
    let err = set(&f.store).unwrap_err();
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

#[test]
fn dependencies_reject_cycles_and_decide_what_is_startable() {
    let f = fixture();
    f.store
        .write(Origin::owner(), |tx| {
            tx.create_plan(
                NewPlan::new("p", "P"),
                EventDraft::new(EventKind::PlanRegistered),
            )?;
            for k in ["a", "b", "c", "d"] {
                tx.create_item(NewItem::new("p", k, DoneRule::Manual))?;
            }
            tx.add_dep("p/b", "p/a", Some("needs the schema"))?;
            tx.add_dep("p/c", "p/b", None)?;
            Ok::<_, Error>(())
        })
        .wait()
        .unwrap();
    let dep = |a: &'static str, b: &'static str| {
        f.store
            .write(Origin::owner(), move |tx| tx.add_dep(a, b, None))
            .wait()
    };
    // a -> c would close a -> c -> b -> a.
    let err = dep("p/a", "p/c").unwrap_err();
    assert!(
        matches!(
            err,
            Error::Invalid {
                what: "dependency",
                ..
            }
        ),
        "{err}"
    );
    assert!(matches!(
        dep("p/a", "p/a").unwrap_err(),
        Error::Invalid { .. }
    ));
    assert_eq!(dep("p/a", "p/zzz").unwrap_err().wire_code(), "not_found");
    // The same edge again is left alone.
    assert!(!dep("p/b", "p/a").unwrap());
    let deps = f.store.read(|v| v.deps("p/b")).wait().unwrap();
    assert_eq!(deps.len(), 1);
    assert_eq!(deps[0].note.as_deref(), Some("needs the schema"));
    assert_eq!(
        f.store.read(|v| v.dependents("p/a")).wait().unwrap().len(),
        1
    );

    let startable = |store: &Store| store.read(|v| v.startable("p")).wait().unwrap();
    assert_eq!(startable(&f.store), ["p/a", "p/d"]);

    // A worker session that is starting or live takes its item out.
    let sid = f
        .store
        .write(Origin::herdd(), |tx| {
            let mut s = NewSession::new("claude", Some(Role::Worker));
            s.item_id = Some("p/d".into());
            Ok::<_, Error>(tx.create_session(s)?.id)
        })
        .wait()
        .unwrap();
    assert_eq!(startable(&f.store), ["p/a"]);
    let sid2 = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&sid2, SessionEnd::Lost, "never seen")
        })
        .wait()
        .unwrap();
    assert_eq!(startable(&f.store), ["p/a", "p/d"]);

    // b becomes startable only when a is done.
    go(&f.store, "p/a", ItemState::Running).unwrap();
    assert_eq!(startable(&f.store), ["p/d"]);
    go(&f.store, "p/a", ItemState::Done).unwrap();
    assert_eq!(startable(&f.store), ["p/b", "p/d"]);
    // Removing the edge frees c.
    assert!(f
        .store
        .write(Origin::owner(), |tx| tx.remove_dep("p/c", "p/b"))
        .wait()
        .unwrap());
    assert_eq!(startable(&f.store), ["p/b", "p/c", "p/d"]);
    assert!(!f
        .store
        .write(Origin::owner(), |tx| tx.remove_dep("p/c", "p/b"))
        .wait()
        .unwrap());
}

#[test]
fn a_fix_verdict_counts_only_for_the_head_the_facts_hold() {
    let f = fixture();
    f.seed();
    f.store
        .write(Origin::herdd(), |tx| {
            tx.set_item(
                "demo/pr",
                ItemPatch {
                    pr_number: Some(Some(12)),
                    ..Default::default()
                },
            )?;
            tx.put_fact(
                FactSource::Forge,
                "pr:example-org/app#12",
                "9f2c1ab",
                &json!({"state": "open", "head": "9f2c1ab"}),
                EventDraft::new(EventKind::FactChanged),
            )?;
            tx.transition_item("demo/pr", ItemState::Running, "t", Default::default())?;
            tx.transition_item("demo/pr", ItemState::Ready, "t", Default::default())?;
            Ok::<_, Error>(())
        })
        .wait()
        .unwrap();
    let verdict = |sha: &'static str, v: Verdict| {
        f.store
            .write(Origin::owner(), move |tx| {
                tx.item_verdict("demo/pr", v, sha, Some("see thread"))
            })
            .wait()
            .unwrap()
    };
    // For an older commit: in the log, does not count, the item row is unchanged.
    let it = verdict("0000000", Verdict::Fix);
    assert_eq!(
        (it.state, it.verdict, it.verdict_sha.as_deref()),
        (ItemState::Ready, None, None)
    );
    assert_eq!(
        f.all_events().pop().unwrap().payload.to_value()["counted"],
        json!(false)
    );
    // `merge` for the head: counts, changes no state.
    assert_eq!(verdict("9f2c1ab", Verdict::Merge).state, ItemState::Ready);
    // `fix` for the head: back to draft.
    let it = verdict("9f2c1ab", Verdict::Fix);
    assert_eq!(it.state, ItemState::Draft);
    let kinds = f.kinds();
    assert_eq!(&kinds[kinds.len() - 2..], ["item.verdict", "item.state"]);
    let e = f.all_events().pop().unwrap();
    assert_eq!(
        e.payload.to_value(),
        json!({"from": "ready", "to": "draft", "why": "verdict fix"})
    );
}

#[test]
fn reports_are_stored_with_their_event() {
    let f = fixture();
    f.seed();
    let r = f
        .store
        .write(Origin::local(Channel::Socket), |tx| {
            tx.file_report("demo/a", "## Report\nAll done.")
        })
        .wait()
        .unwrap();
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "item.report");
    assert_eq!(e.payload.to_value(), json!({"report": r.id, "bytes": 19}));
    let reports = f.store.read(|v| v.reports("demo/a")).wait().unwrap();
    assert_eq!(reports.as_slice(), std::slice::from_ref(&r));
    assert_eq!(
        f.store
            .read(move |v| v.report(r.id))
            .wait()
            .unwrap()
            .unwrap()
            .body,
        "## Report\nAll done."
    );
    assert_eq!(
        f.store
            .write(Origin::owner(), |tx| tx.file_report("demo/zzz", "x"))
            .wait()
            .unwrap_err()
            .wire_code(),
        "not_found"
    );
}

#[test]
fn plans_are_created_and_changed_with_their_events() {
    let f = fixture();
    f.seed();
    let plans = f.store.read(|v| v.plans()).wait().unwrap();
    let ids: Vec<&str> = plans.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["adhoc", "demo"]);
    let p = f
        .store
        .write(Origin::owner(), |tx| {
            tx.update_plan(
                "demo",
                PlanPatch {
                    state: Some(PlanState::Archived),
                    ..Default::default()
                },
                EventDraft::new(EventKind::PlanRegistered).field("archived", true),
            )
        })
        .wait()
        .unwrap();
    assert_eq!(p.state, PlanState::Archived);
    let e = f.all_events().pop().unwrap();
    assert_eq!(
        (e.kind.as_str(), e.plan_id.as_deref()),
        ("plan.registered", Some("demo"))
    );
    let dup = f
        .store
        .write(Origin::owner(), |tx| {
            tx.create_plan(
                NewPlan::new("demo", "again"),
                EventDraft::new(EventKind::PlanRegistered),
            )
        })
        .wait()
        .unwrap_err();
    assert_eq!(dup.wire_code(), "precondition");
    let bad = f
        .store
        .write(Origin::owner(), |tx| {
            tx.create_plan(
                NewPlan::new("Bad Id", "x"),
                EventDraft::new(EventKind::PlanRegistered),
            )
        })
        .wait()
        .unwrap_err();
    assert_eq!(bad.wire_code(), "bad_request");
    let items = f
        .store
        .read(|v| {
            v.items(&ItemFilter {
                plan: Some("demo".into()),
                states: vec![ItemState::Todo],
            })
        })
        .wait()
        .unwrap();
    assert_eq!(items.len(), 2);
}

#[test]
fn a_verdict_without_a_fact_is_logged_and_changes_nothing() {
    // No PR or branch fact holds a head, so the verdict does not count.
    let f = fixture();
    f.seed();
    f.store
        .write(Origin::herdd(), |tx| {
            tx.set_item(
                "demo/pr",
                ItemPatch {
                    pr_number: Some(Some(12)),
                    ..Default::default()
                },
            )?;
            tx.transition_item("demo/pr", ItemState::Running, "t", Default::default())?;
            tx.transition_item("demo/pr", ItemState::Ready, "t", Default::default())?;
            Ok::<_, Error>(())
        })
        .wait()
        .unwrap();
    let before = item(&f.store, "demo/pr");
    f.clock.advance(5_000);
    let it = f
        .store
        .write(Origin::owner(), |tx| {
            tx.item_verdict("demo/pr", Verdict::Fix, "9f2c1ab", Some("needs work"))
        })
        .wait()
        .unwrap();
    assert_eq!(it, before, "the item row is unchanged");
    assert_eq!(item(&f.store, "demo/pr"), before);
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "item.verdict", "and no item.state follows");
    assert_eq!(
        e.payload.to_value(),
        json!({"verdict": "fix", "sha": "9f2c1ab", "counted": false, "note": "needs work"})
    );
}

#[test]
fn a_verdict_counts_for_a_prefix_of_seven_in_any_case_and_stores_the_whole_head() {
    const HEAD: &str = "9f2c1ab3e5d7f9a1c3e5d7f9a1c3e5d7f9a1c3e5";
    let f = fixture();
    f.seed();
    f.store
        .write(Origin::herdd(), |tx| {
            tx.set_item(
                "demo/pr",
                ItemPatch {
                    pr_number: Some(Some(12)),
                    ..Default::default()
                },
            )?;
            tx.put_fact(
                FactSource::Forge,
                "pr:example-org/app#12",
                HEAD,
                &json!({"state": "open", "head": HEAD}),
                EventDraft::new(EventKind::FactChanged),
            )?;
            Ok::<_, Error>(())
        })
        .wait()
        .unwrap();
    let verdict = |sha: &'static str| {
        f.store
            .write(Origin::owner(), move |tx| {
                tx.item_verdict("demo/pr", Verdict::Merge, sha, None)
            })
            .wait()
            .unwrap()
    };
    // Six characters: too short, even as a prefix of the head.
    assert_eq!(verdict("9f2c1a").verdict, None);
    assert_eq!(
        f.all_events().pop().unwrap().payload.to_value(),
        json!({"verdict": "merge", "sha": "9f2c1a", "counted": false})
    );
    // Seven, in upper case: counts, the event holds it in lower case, the row the head.
    let it = verdict("9F2C1AB");
    assert_eq!(
        (it.verdict, it.verdict_sha.as_deref()),
        (Some(Verdict::Merge), Some(HEAD))
    );
    assert_eq!(
        f.all_events().pop().unwrap().payload.to_value(),
        json!({"verdict": "merge", "sha": "9f2c1ab", "counted": true})
    );
}

#[test]
fn a_verdict_that_does_not_count_does_not_replace_one_that_does() {
    // data.md section 3: the row holds the latest COUNTED verdict.
    let f = fixture();
    f.seed();
    f.store
        .write(Origin::herdd(), |tx| {
            tx.set_item(
                "demo/pr",
                ItemPatch {
                    pr_number: Some(Some(12)),
                    ..Default::default()
                },
            )?;
            tx.put_fact(
                FactSource::Forge,
                "pr:example-org/app#12",
                "9f2c1ab",
                &json!({"state": "open", "head": "9f2c1ab"}),
                EventDraft::new(EventKind::FactChanged),
            )?;
            tx.transition_item("demo/pr", ItemState::Running, "t", Default::default())?;
            tx.transition_item("demo/pr", ItemState::Ready, "t", Default::default())?;
            Ok::<_, Error>(())
        })
        .wait()
        .unwrap();
    let verdict = |sha: &'static str, v: Verdict| {
        f.store
            .write(Origin::owner(), move |tx| {
                tx.item_verdict("demo/pr", v, sha, None)
            })
            .wait()
            .unwrap()
    };
    // `merge` for the head: counted and stored.
    let it = verdict("9f2c1ab", Verdict::Merge);
    assert_eq!(
        (it.verdict, it.verdict_sha.as_deref()),
        (Some(Verdict::Merge), Some("9f2c1ab"))
    );
    // A late `fix` for an older commit: in the log, not counted, and the
    // row still holds the verdict that counts for the head.
    f.clock.advance(5_000);
    let it = verdict("0000000", Verdict::Fix);
    assert_eq!(
        (it.state, it.verdict, it.verdict_sha.as_deref()),
        (ItemState::Ready, Some(Verdict::Merge), Some("9f2c1ab"))
    );
    assert_eq!(it.updated_at, T0, "the row was not written");
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "item.verdict");
    assert_eq!(
        e.payload.to_value(),
        json!({"verdict": "fix", "sha": "0000000", "counted": false})
    );
    // The head moves on: the stored verdict no longer counts, and one that
    // does not count either still leaves the row as it was.
    f.store
        .write(Origin::herdd(), |tx| {
            tx.put_fact(
                FactSource::Forge,
                "pr:example-org/app#12",
                "77aa77a",
                &json!({"state": "open", "head": "77aa77a"}),
                EventDraft::new(EventKind::FactChanged),
            )
        })
        .wait()
        .unwrap();
    let it = verdict("0000000", Verdict::Fix);
    assert_eq!(
        (it.verdict, it.verdict_sha.as_deref()),
        (Some(Verdict::Merge), Some("9f2c1ab"))
    );
    // And a counted one always replaces it.
    let it = verdict("77aa77a", Verdict::Merge);
    assert_eq!(
        (it.verdict, it.verdict_sha.as_deref()),
        (Some(Verdict::Merge), Some("77aa77a"))
    );
}

#[test]
fn an_imported_item_arrives_in_its_state_with_its_times() {
    // data.md section 10: `prs[].status` → state (blocked with
    // blocked_from = running), `prs[].started`, `prs[].updated` →
    // started_at, updated_at; item.created with "imported": true.
    let f = fixture();
    f.seed();
    let started = T0 - 86_400_000 * 3;
    let updated = T0 - 86_400_000;
    let blocked = f
        .store
        .write(Origin::owner(), move |tx| {
            let mut new = NewItem::new("demo", "ACME-123", DoneRule::PrMerged);
            new.repo = Some("example-org/app".into());
            new.extra.insert("v1_review".into(), json!("merge"));
            let mut imp = ImportedItem::new(new, ItemState::Blocked);
            imp.blocked_from = Some(ItemState::Running);
            imp.started_at = Some(started);
            imp.updated_at = Some(updated);
            tx.import_item(imp)
        })
        .wait()
        .unwrap();
    assert_eq!(
        (blocked.state, blocked.blocked_from),
        (ItemState::Blocked, Some(ItemState::Running))
    );
    assert_eq!(
        (
            blocked.created_at,
            blocked.started_at,
            blocked.updated_at,
            blocked.done_at
        ),
        (started, Some(started), updated, None)
    );
    assert_eq!(
        blocked.verdict, None,
        "an imported verdict never satisfies a gate"
    );
    assert_eq!(item(&f.store, "demo/ACME-123"), blocked);
    // One event: item.created, at the time of the import. No item.state.
    let e = f.all_events().pop().unwrap();
    assert_eq!((e.kind.as_str(), e.ts), ("item.created", T0));
    assert_eq!(
        e.payload.to_value(),
        json!({
            "done_rule": "pr_merged",
            "imported": true,
            "state": "blocked",
            "blocked_from": "running",
        })
    );
    // The state machine goes on from there.
    assert_eq!(
        milestone(&f.store, "demo/ACME-123", Milestone::Unblocked)
            .unwrap()
            .state,
        ItemState::Running
    );

    // `merged` → done: done_at is the time it was last updated.
    let done = f
        .store
        .write(Origin::owner(), move |tx| {
            let mut imp = ImportedItem::new(
                NewItem::new("demo", "old", DoneRule::PrMerged),
                ItemState::Done,
            );
            imp.updated_at = Some(updated);
            tx.import_item(imp)
        })
        .wait()
        .unwrap();
    assert_eq!(
        (done.state, done.created_at, done.updated_at, done.done_at),
        (ItemState::Done, updated, updated, Some(updated))
    );
    // Without times: the time of the import.
    let plain = f
        .store
        .write(Origin::owner(), |tx| {
            tx.import_item(ImportedItem::new(
                NewItem::new("demo", "plain", DoneRule::PrMerged),
                ItemState::Draft,
            ))
        })
        .wait()
        .unwrap();
    assert_eq!(
        (plain.created_at, plain.updated_at, plain.started_at),
        (T0, T0, None)
    );

    // What is refused, and writes nothing.
    let head = f.store.head();
    let refused = |imp: ImportedItem| {
        f.store
            .write(Origin::owner(), move |tx| tx.import_item(imp))
            .wait()
            .unwrap_err()
    };
    let new = |key: &str| NewItem::new("demo", key, DoneRule::PrMerged);
    // blocked needs the state to return to, and only blocked has one.
    assert!(matches!(
        refused(ImportedItem::new(new("x1"), ItemState::Blocked)),
        Error::Invalid {
            what: "blocked_from",
            ..
        }
    ));
    let mut imp = ImportedItem::new(new("x2"), ItemState::Blocked);
    imp.blocked_from = Some(ItemState::Ready);
    assert!(matches!(
        refused(imp),
        Error::Invalid {
            what: "blocked_from",
            ..
        }
    ));
    let mut imp = ImportedItem::new(new("x3"), ItemState::Draft);
    imp.blocked_from = Some(ItemState::Running);
    assert!(matches!(
        refused(imp),
        Error::Invalid {
            what: "blocked_from",
            ..
        }
    ));
    let mut imp = ImportedItem::new(new("x4"), ItemState::Ready);
    imp.done_at = Some(T0);
    assert!(matches!(
        refused(imp),
        Error::Invalid {
            what: "done_at",
            ..
        }
    ));
    // Re-runnable: an item that exists is left alone.
    assert!(matches!(
        refused(ImportedItem::new(new("plain"), ItemState::Done)),
        Error::Precondition {
            reason: "state",
            ..
        }
    ));
    assert_eq!(f.store.head(), head);
    assert_eq!(item(&f.store, "demo/plain").state, ItemState::Draft);

    // A report carried over keeps the time it was written.
    let written = T0 - 86_400_000 * 2;
    let r = f
        .store
        .write(Origin::owner(), move |tx| {
            tx.import_report("demo/old", "## Worker report\nDone.", written)
        })
        .wait()
        .unwrap();
    assert_eq!(r.created_at, written);
    assert_eq!(
        f.store
            .read(|v| v.reports("demo/old"))
            .wait()
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&r)
    );
    let e = f.all_events().pop().unwrap();
    assert_eq!((e.kind.as_str(), e.ts), ("item.report", T0));
    assert_eq!(
        e.payload.to_value(),
        json!({"report": r.id, "bytes": 22, "imported": true, "created_at": written})
    );
    assert!(f.store.verify().wait().unwrap().is_empty());
}

/// The mistake this catches: answering "when" from an item's row. An import writes the row's
/// times itself, so a caller can date an item in the future or the past. `item_log` answers
/// from the event log alone: herd's clock, and how the item came to its state.
#[test]
fn the_item_log_says_when_and_how_by_herds_own_clock() {
    let f = fixture();
    f.seed();
    let log = |id: &'static str| f.store.read(move |v| v.item_log(id)).wait().unwrap();
    // No such item, or nothing in the log about it.
    assert_eq!(log("demo/none"), ItemLog::default());
    let made = log("demo/a");
    let seq = made.changed.unwrap().0;
    assert_eq!((made.made_at, made.changed), (Some(T0), Some((seq, T0))));
    assert_eq!(
        made.state,
        Some(ItemStateMark {
            seq,
            at: T0,
            to: "todo".into(),
            why: None
        })
    );
    // An item that arrives `done`, dated in the future: the log has herd's time, and says
    // it arrived that way.
    f.clock.advance(1000);
    let ahead = T0 + 86_400_000 * 365;
    f.store
        .write(Origin::local(Channel::Socket), move |tx| {
            let mut imp = ImportedItem::new(
                NewItem::new("demo", "old", DoneRule::PrMerged),
                ItemState::Done,
            );
            imp.created_at = Some(ahead);
            imp.updated_at = Some(ahead);
            tx.import_item(imp)
        })
        .wait()
        .unwrap();
    assert_eq!(item(&f.store, "demo/old").done_at, Some(ahead));
    let old = log("demo/old");
    assert_eq!(old.made_at, Some(T0 + 1000));
    let mark = old.state.unwrap();
    assert_eq!(
        (mark.at, mark.to.as_str(), mark.why),
        (T0 + 1000, "done", None)
    );
    // A change moves `changed` and not `state`; a transition moves both, with its `why`.
    f.clock.advance(1000);
    f.store
        .write(Origin::owner(), |tx| {
            tx.add_dep("demo/pr", "demo/a", None)?;
            tx.transition_item(
                "demo/a",
                ItemState::Running,
                "worker live",
                TransitionData::default(),
            )
        })
        .wait()
        .unwrap();
    let pr = log("demo/pr");
    assert_eq!(pr.made_at, Some(T0));
    assert_eq!(pr.changed.unwrap().1, T0 + 2000);
    assert_eq!(pr.state.unwrap().at, T0);
    let a = log("demo/a");
    let mark = a.state.unwrap();
    assert_eq!(a.changed, Some((mark.seq, T0 + 2000)));
    assert_eq!(
        (mark.to.as_str(), mark.why.as_deref()),
        ("running", Some("worker live"))
    );
    assert!(mark.seq > pr.changed.unwrap().0);
}

/// The mistake this catches: passing over more than the changes of the commands named. A
/// caller that reads the log "without" some commands wants their `item.changed` events
/// left out of `changed`, and nothing else: not a change with another cause or with none,
/// and never the event that made the item or set its state.
#[test]
fn the_item_log_passes_over_only_the_changes_the_named_commands_caused() {
    let f = fixture();
    f.seed();
    let without = |causes: &[&str]| {
        let causes: Vec<String> = causes.iter().map(|c| c.to_string()).collect();
        f.store
            .read(move |v| v.item_log_without("demo/a", &causes))
            .wait()
            .unwrap()
    };
    let made = without(&[]);
    let branch = |cause: Option<&'static str>, name: &'static str| {
        f.clock.advance(1000);
        let origin = match cause {
            Some(c) => Origin::herdd().caused_by(c),
            None => Origin::herdd(),
        };
        f.store
            .write(origin, move |tx| {
                tx.set_item(
                    "demo/a",
                    ItemPatch {
                        branch: Some(Some(name.to_string())),
                        ..ItemPatch::default()
                    },
                )
            })
            .wait()
            .unwrap();
    };
    // A change one command caused: passed over for that command only.
    branch(Some("c_start_1"), "example-user/one");
    assert_eq!(without(&[]).changed.unwrap().1, T0 + 1000);
    assert_eq!(without(&["c_other"]).changed.unwrap().1, T0 + 1000);
    assert_eq!(without(&["c_other", "c_start_1"]), made);
    // A change with no cause is nobody's to pass over, whatever is named.
    branch(None, "example-user/two");
    assert_eq!(without(&["c_start_1"]).changed.unwrap().1, T0 + 2000);
    // Of two changes with causes, the newest that is not named counts.
    branch(Some("c_start_2"), "example-user/three");
    assert_eq!(without(&["c_start_2"]).changed.unwrap().1, T0 + 2000);
    assert_eq!(without(&["c_start_1"]).changed.unwrap().1, T0 + 3000);
    // A transition is never passed over, and `made_at` and `state` are read as ever.
    f.clock.advance(1000);
    f.store
        .write(Origin::herdd().caused_by("c_start_2"), |tx| {
            tx.transition_item(
                "demo/a",
                ItemState::Running,
                "worker live",
                TransitionData::default(),
            )
        })
        .wait()
        .unwrap();
    let all = f.store.read(|v| v.item_log("demo/a")).wait().unwrap();
    assert_eq!(all.changed.unwrap().1, T0 + 4000);
    assert_eq!(without(&["c_start_1", "c_start_2"]), all);
    assert_eq!(all, without(&[]));
}

#[test]
fn a_dependency_that_is_not_there_refuses_the_item_before_anything_is_written() {
    let f = fixture();
    f.seed();
    let head = f.store.head();
    let create = |deps: &[&str]| {
        let mut new = NewItem::new("demo", "n", DoneRule::Manual);
        new.depends_on = deps.iter().map(|d| d.to_string()).collect();
        f.store
            .write(Origin::owner(), move |tx| tx.create_item(new))
            .wait()
    };
    assert_eq!(
        create(&["demo/a", "demo/missing"]).unwrap_err().wire_code(),
        "not_found"
    );
    assert!(matches!(
        create(&["demo/n"]).unwrap_err(),
        Error::Invalid {
            what: "dependency",
            ..
        }
    ));
    assert_eq!(f.store.head(), head);
    // An edge named twice is one edge.
    create(&["demo/a", "demo/a", "demo/pr"]).unwrap();
    let deps: Vec<String> = f
        .store
        .read(|v| v.deps("demo/n"))
        .wait()
        .unwrap()
        .into_iter()
        .map(|d| d.depends_on)
        .collect();
    assert_eq!(deps, ["demo/a", "demo/pr"]);
    assert_eq!(
        f.all_events().pop().unwrap().payload.to_value(),
        json!({"done_rule": "manual", "depends_on": ["demo/a", "demo/pr"]})
    );
}

/// A `session.start` command for `session`, approved and running.
fn running_start(f: &Fixture, id: &'static str, session: &str) -> herd_store::Running {
    let cmd = NewCommand::new(id, CommandKind::SessionStart, Decided::Approved)
        .params(json!({"role": "worker", "item": "demo/a"}))
        .subject(Subject::session(session).with_item("demo/a"))
        .expires_at(T0 + 600_000)
        .level(Level::Click);
    let stored = f
        .store
        .write(Origin::herdd(), move |tx| tx.submit_command(cmd))
        .wait()
        .unwrap();
    assert!(stored.is_new());
    match f
        .store
        .record_intent(id, |_, _| Ok(IntentCheck::Go))
        .wait()
        .unwrap()
    {
        Intent::Started(run) => run,
        other => panic!("{other:?}"),
    }
}

fn session_for(f: &Fixture, role: Role, item: &str) -> String {
    let mut s = NewSession::new("claude", Some(role));
    s.plan_id = Some("demo".into());
    s.item_id = Some(item.into());
    f.store
        .write(Origin::herdd(), move |tx| tx.create_session(s))
        .wait()
        .unwrap()
        .id
}

#[test]
fn a_workers_item_runs_when_its_start_is_done_in_the_same_transaction() {
    // Not at binding; in finish_with of the session.start, so the
    // item move and cmd.finished are one transaction, and a failed start never moves it.
    let f = fixture();
    f.seed();
    let w = session_for(&f, Role::Worker, "demo/a");
    // Binding does not move the item.
    let wid = w.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&wid, "t1", "w1:p1", false)
        })
        .wait()
        .unwrap();
    assert_eq!(item(&f.store, "demo/a").state, ItemState::Todo);

    // A start that fails (finished failed, start_item_run not called): still todo.
    let run = running_start(&f, "c_start_fail1", &w);
    f.store
        .finish(
            run,
            Outcome::Failed {
                reason: "trust".into(),
                result: None,
            },
        )
        .wait()
        .unwrap();
    assert_eq!(item(&f.store, "demo/a").state, ItemState::Todo);

    // A finish whose transaction fails after start_item_run: nothing of it is kept.
    let run = running_start(&f, "c_start_fail2", &w);
    let wid = w.clone();
    let err = f
        .store
        .finish_with(run, Outcome::Done { result: None }, move |tx, _| {
            tx.start_item_run(&wid, Some("base000"))?;
            Err(Error::Rule(
                "the closure fails after moving the item".into(),
            ))
        })
        .wait()
        .unwrap_err();
    assert!(matches!(err, Error::Rule(_)));
    assert_eq!(item(&f.store, "demo/a").state, ItemState::Todo);
    let cmd = f
        .store
        .read(|v| v.command("c_start_fail2"))
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!(
        cmd.status,
        CommandStatus::Running,
        "the finish rolled back whole"
    );

    // The start is done: item.state and cmd.finished commit together.
    let run = running_start(&f, "c_start_done1", &w);
    let before = f.store.head();
    let wid = w.clone();
    let moved = std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = moved.clone();
    let cmd = f
        .store
        .finish_with(run, Outcome::Done { result: None }, move |tx, _| {
            *slot.lock().unwrap() = tx.start_item_run(&wid, Some("base123"))?;
            Ok(())
        })
        .wait()
        .unwrap();
    assert_eq!(cmd.status, CommandStatus::Done);
    let moved = moved.lock().unwrap().clone().expect("the item moved");
    assert_eq!(moved.state, ItemState::Running);
    assert_eq!(moved.base_sha.as_deref(), Some("base123"));
    assert_eq!(moved.started_at, Some(T0));
    let ev = f
        .store
        .events(EventQuery::after(before))
        .wait()
        .unwrap()
        .events;
    let kinds: Vec<&str> = ev.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, ["cmd.finished", "item.state"]);
    assert_eq!(
        ev[1].payload.to_value(),
        json!({"from": "todo", "to": "running", "why": "worker live"})
    );
    assert_eq!(ev[1].cause.as_deref(), Some("c_start_done1"));

    // Not todo any more, not a worker, no item: None and nothing written.
    let head = f.store.head();
    let reviewer = session_for(&f, Role::Reviewer, "demo/pr");
    let head_after_create = f.store.head();
    assert!(head_after_create.seq > head.seq);
    let unmanaged = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.create_session(NewSession::new("claude", Some(Role::Worker)))
        })
        .wait()
        .unwrap()
        .id;
    let head = f.store.head();
    for sid in [w.clone(), reviewer, unmanaged] {
        let none = f
            .store
            .write(Origin::herdd(), move |tx| tx.start_item_run(&sid, None))
            .wait()
            .unwrap();
        assert_eq!(none, None);
    }
    assert_eq!(f.store.head(), head);
    assert_eq!(item(&f.store, "demo/pr").state, ItemState::Todo);
}

#[test]
fn a_plan_has_a_planner_and_a_session_finds_its_plans() {
    let f = fixture();
    f.seed();
    f.store
        .write(Origin::owner(), |tx| {
            tx.create_plan(
                NewPlan::new("other", "Other"),
                EventDraft::new(EventKind::PlanRegistered),
            )
        })
        .wait()
        .unwrap();
    let p = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.create_session(NewSession::new("claude", Some(Role::Planner)))
        })
        .wait()
        .unwrap()
        .id;
    let plans_of = |sid: &str| {
        let sid = sid.to_string();
        f.store
            .read(move |v| v.plans_of_planner(&sid))
            .wait()
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect::<Vec<_>>()
    };
    assert!(plans_of(&p).is_empty());
    let set = |plan: &'static str, s: Option<String>| {
        f.store
            .write(Origin::herdd(), move |tx| {
                tx.set_planner(plan, s.as_deref())
            })
            .wait()
    };
    let plan = set("other", Some(p.clone())).unwrap();
    assert_eq!(plan.planner_session_id.as_deref(), Some(p.as_str()));
    let e = f.all_events().pop().unwrap();
    assert_eq!(
        (e.kind.as_str(), e.plan_id.as_deref()),
        ("plan.registered", Some("other"))
    );
    assert_eq!(e.payload.to_value(), json!({"planner": p}));
    set("demo", Some(p.clone())).unwrap();
    assert_eq!(plans_of(&p), ["demo", "other"]);
    // The same planner again writes nothing.
    let head = f.store.head();
    set("demo", Some(p.clone())).unwrap();
    assert_eq!(f.store.head(), head);
    // Cleared: plan.registered with a null planner.
    set("demo", None).unwrap();
    assert_eq!(
        f.all_events().pop().unwrap().payload.to_value(),
        json!({"planner": null})
    );
    assert_eq!(plans_of(&p), ["other"]);
    // A session or plan that is not there.
    let head = f.store.head();
    assert!(matches!(
        set("demo", Some("s_01JNOPE0000000000000000000".into())),
        Err(Error::NotFound {
            what: "session",
            ..
        })
    ));
    assert!(matches!(
        set("nope", Some(p.clone())),
        Err(Error::NotFound { what: "plan", .. })
    ));
    assert_eq!(f.store.head(), head);
}

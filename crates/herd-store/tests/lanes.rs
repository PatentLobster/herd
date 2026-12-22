//! What the store keeps for lanes (data.md section 3): the switch of a lane is a grant that
//! names its lane and light, and an item is forced Lit while it has a row in `lit_holds`.

mod common;

use common::*;
use herd_protocol::Light;
use herd_store::model::*;
use herd_store::Error;
use serde_json::json;

fn switch(id: &str, expires: Ms) -> NewGrant {
    NewGrant {
        id: id.into(),
        origin: GrantOrigin::Lane,
        plan_id: None,
        repo: None,
        kinds: vec![CommandKind::NudgeContinue],
        level: Level::Auto,
        expires_at: expires,
    }
}

#[test]
fn a_switch_is_a_grant_that_names_its_lane_and_light() {
    let f = fixture();
    let g = f
        .store
        .write(Origin::owner(), |tx| {
            tx.create_lane_grant(switch("g_lane_0001", T0 + 3_600_000), "docs", Light::Dark)
        })
        .wait()
        .unwrap();
    assert_eq!(g.origin, "lane");
    assert_eq!(
        (g.lane.as_deref(), g.light.as_deref()),
        (Some("docs"), Some("dark"))
    );
    assert!(g.is_switch());
    assert_eq!(g.switch(), Some(("docs", Light::Dark)));
    assert_eq!(g.kind_list(), [CommandKind::NudgeContinue]);
    assert_eq!(g.level_value(), Level::Auto);
    // grant.created says which lane and which light; the loosening is on the log (I4).
    let events = f.all_events();
    let made = events.iter().find(|e| e.kind == "grant.created").unwrap();
    let p = made.payload.to_value();
    assert_eq!((&p["lane"], &p["light"]), (&json!("docs"), &json!("dark")));
    assert_eq!(events.last().unwrap().kind, "policy.loosened");
    // It reads back the same, and an away grant has neither.
    let away = NewGrant {
        id: "g_away_0001".into(),
        origin: GrantOrigin::Away,
        ..switch("x", T0 + 3_600_000)
    };
    f.store
        .write(Origin::owner(), move |tx| tx.create_grant(away))
        .wait()
        .unwrap();
    let live = f.store.read(|v| v.live_grants(T0)).wait().unwrap();
    assert_eq!(live.len(), 2);
    let by = |id: &str| live.iter().find(|g| g.id == id).unwrap().clone();
    assert_eq!(by("g_lane_0001"), g);
    assert!(!by("g_away_0001").is_switch());
    assert_eq!(by("g_away_0001").switch(), None);
    // Clamped like any grant: no kind left ends it.
    f.store
        .write(Origin::herdd(), |tx| {
            tx.clamp_grant("g_lane_0001", &[], T0 + 3_600_000)
        })
        .wait()
        .unwrap();
    let live = f.store.read(|v| v.live_grants(T0)).wait().unwrap();
    assert_eq!(
        live.iter().map(|g| g.id.as_str()).collect::<Vec<_>>(),
        ["g_away_0001"]
    );
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn a_switch_needs_a_lane_and_has_no_scope_of_its_own() {
    let f = fixture();
    let bad = |g: NewGrant, lane: &'static str| {
        f.store
            .write(Origin::owner(), move |tx| {
                tx.create_lane_grant(g, lane, Light::Dim)
            })
            .wait()
            .unwrap_err()
    };
    // Not a lane name.
    let e = bad(switch("g_lane_0001", T0 + 60_000), "Not A Lane");
    assert!(matches!(e, Error::Invalid { .. }), "{e}");
    // A plan or a repository: the lane's match is the scope.
    let mut g = switch("g_lane_0002", T0 + 60_000);
    g.repo = Some("example-org/app".into());
    let e = bad(g, "docs");
    assert!(matches!(e, Error::Invalid { .. }), "{e}");
    // Another origin.
    let mut g = switch("g_lane_0003", T0 + 60_000);
    g.origin = GrantOrigin::Away;
    let e = bad(g, "docs");
    assert!(matches!(e, Error::Invalid { .. }), "{e}");
    // And a grant of origin lane cannot be stored without its lane.
    let e = f
        .store
        .write(Origin::owner(), |tx| {
            tx.create_grant(switch("g_lane_0004", T0 + 60_000))
        })
        .wait()
        .unwrap_err();
    assert!(matches!(e, Error::Invalid { .. }), "{e}");
    assert!(f
        .store
        .read(|v| v.live_grants(T0))
        .wait()
        .unwrap()
        .is_empty());
}

fn session(id: &str) -> Actor {
    Actor {
        kind: ActorKind::Session,
        id: id.into(),
    }
}

fn owner() -> Actor {
    Origin::owner().actor
}

/// Adds a hold to `demo/a`; returns the hold's id and whether it is new.
fn hold(f: &Fixture, source: HoldSource, by: Actor, reason: &'static str) -> (String, bool) {
    f.store
        .write(Origin::herdd(), move |tx| {
            let (h, new) = tx.hold_lit("demo/a", source, &by, reason)?;
            Ok::<_, Error>((h.id(), new))
        })
        .wait()
        .unwrap()
}

/// The holds of `demo/a` as `(id, reason)`, oldest first.
fn holds(f: &Fixture) -> Vec<(String, String)> {
    f.store
        .read(|v| v.lit_holds("demo/a"))
        .wait()
        .unwrap()
        .into_iter()
        .map(|h| (h.id(), h.reason))
        .collect()
}

fn clear(f: &Fixture, ids: &[&str]) -> Result<Vec<String>, Error> {
    let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
    f.store
        .write(Origin::owner(), move |tx| {
            Ok::<_, Error>(
                tx.clear_lit("demo/a", &ids)?
                    .iter()
                    .map(LitHold::id)
                    .collect(),
            )
        })
        .wait()
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn an_item_is_forced_lit_while_it_has_a_hold() {
    let f = fixture();
    f.seed();
    assert!(holds(&f).is_empty());
    let (id, new) = hold(
        &f,
        HoldSource::Force,
        session("s_1"),
        "the worker asked a question",
    );
    assert_eq!((id.as_str(), new), ("force:session:s_1", true));
    let all = f.store.read(|v| v.lit_holds_all()).wait().unwrap();
    assert_eq!(all.len(), 1);
    let h = &all[0];
    assert_eq!(
        (h.item_id.as_str(), h.source.as_str(), h.holder.as_str()),
        ("demo/a", "force", "session:s_1")
    );
    assert_eq!((h.by_kind.as_str(), h.by_id.as_str()), ("session", "s_1"));
    assert_eq!(h.made_at, T0);
    // The wire form says what made it, why, who and when.
    assert_eq!(
        serde_json::to_value(h.wire()).unwrap(),
        json!({"id": "force:session:s_1", "source": "force",
               "reason": "the worker asked a question",
               "by": {"kind": "session", "id": "s_1"},
               "at": herd_protocol::format_ms(T0)})
    );
    // A tightening on the log, which names the hold; the row points at it.
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "policy.tightened");
    assert_eq!(e.seq, h.cause_seq);
    let p = e.payload.to_value();
    assert_eq!(
        (&p["what"], &p["detail"], &p["reason"]),
        (
            &json!("lit"),
            &json!("demo/a"),
            &json!("the worker asked a question")
        )
    );
    assert_eq!(
        (&p["hold"], &p["source"], &p["by"]),
        (
            &json!("force:session:s_1"),
            &json!("force"),
            &json!({"kind": "session", "id": "s_1"})
        )
    );
    // An item herd does not know, and a reason that says nothing.
    for (item, reason) in [("demo/none", "x"), ("demo/a", "  ")] {
        let e = f
            .store
            .write(Origin::herdd(), move |tx| {
                tx.hold_lit(item, HoldSource::Force, &owner(), reason)
            })
            .wait()
            .unwrap_err();
        assert!(
            matches!(e, Error::NotFound { .. } | Error::Invalid { .. }),
            "{e}"
        );
    }
    assert_eq!(holds(&f).len(), 1);
    // Cleared: a loosening on the log that lists what was lifted, and no hold is left.
    assert_eq!(clear(&f, &["force:session:s_1"]).unwrap(), [id]);
    assert!(holds(&f).is_empty());
    assert!(f
        .store
        .read(|v| v.lit_holds_all())
        .wait()
        .unwrap()
        .is_empty());
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "policy.loosened");
    let p = e.payload.to_value();
    assert_eq!(
        (&p["what"], &p["detail"], &p["left"]),
        (&json!("lit"), &json!("demo/a"), &json!(0))
    );
    assert_eq!(p["holds"][0]["id"], "force:session:s_1");
    assert_eq!(p["holds"][0]["reason"], "the worker asked a question");
    // Clearing nothing changes nothing and says nothing.
    let n = f.all_events().len();
    assert!(clear(&f, &[]).unwrap().is_empty());
    assert_eq!(f.all_events().len(), n);
    assert!(f.store.verify().wait().unwrap().is_empty());
}

/// Who may change which hold. A caller's `lit.force` has a place of its own, so it replaces
/// that caller's earlier one and nothing else: not another caller's, and not the hold herd
/// made for a move, even with the same words. If two holds shared a place, the later one
/// would take the earlier one out of what a clear shows the owner.
#[test]
fn a_hold_is_replaced_only_in_its_own_place() {
    let f = fixture();
    f.seed();
    let moved = "moved into lane docs when its repository changed";
    assert_eq!(
        hold(&f, HoldSource::Move, session("s_1"), moved),
        ("move".to_string(), true)
    );
    // The same session forces with the words of the move: a second hold, not the first.
    assert!(hold(&f, HoldSource::Force, session("s_1"), moved).1);
    // Another session, the owner and a shell each have their own.
    assert!(hold(&f, HoldSource::Force, session("s_2"), "asked a question").1);
    assert!(hold(&f, HoldSource::Force, owner(), "hands off").1);
    let local = Origin::local(Channel::Socket).actor;
    assert!(hold(&f, HoldSource::Force, local.clone(), "from a shell").1);
    assert_eq!(
        holds(&f),
        pairs(&[
            ("move", moved),
            ("force:session:s_1", moved),
            ("force:session:s_2", "asked a question"),
            ("force:owner", "hands off"),
            ("force:local", "from a shell"),
        ])
    );
    // A caller's second force replaces its own first, and no event when nothing changes.
    f.clock.advance(1_000);
    assert!(
        hold(
            &f,
            HoldSource::Force,
            session("s_1"),
            "waiting for a review"
        )
        .1
    );
    let n = f.all_events().len();
    assert!(
        !hold(
            &f,
            HoldSource::Force,
            session("s_1"),
            "waiting for a review"
        )
        .1
    );
    assert!(!hold(&f, HoldSource::Force, session("s_2"), "asked a question").1);
    assert_eq!(f.all_events().len(), n);
    // The replaced hold is the newest now; every other one is as it was.
    assert_eq!(
        holds(&f),
        pairs(&[
            ("move", moved),
            ("force:session:s_2", "asked a question"),
            ("force:owner", "hands off"),
            ("force:local", "from a shell"),
            ("force:session:s_1", "waiting for a review"),
        ])
    );
    let made = |f: &Fixture, id: &str| {
        let all = f.store.read(|v| v.lit_holds("demo/a")).wait().unwrap();
        all.iter().find(|h| h.id() == id).unwrap().made_at
    };
    assert_eq!(made(&f, "move"), T0);
    assert_eq!(made(&f, "force:session:s_1"), T0 + 1_000);
    // A move on replaces the hold of the earlier move, whoever made it, and no force.
    let on = "moved from lane docs into lane site when its repository changed";
    assert!(hold(&f, HoldSource::Move, session("s_2"), on).1);
    assert!(!hold(&f, HoldSource::Move, session("s_2"), on).1);
    let all = f.store.read(|v| v.lit_holds("demo/a")).wait().unwrap();
    let mv = all.iter().find(|h| h.id() == "move").unwrap();
    assert_eq!((mv.reason.as_str(), mv.by_id.as_str()), (on, "s_2"));
    assert_eq!(all.len(), 5);
    assert!(f.store.verify().wait().unwrap().is_empty());
}

/// A clear lifts the holds it names and no other, and all of them or none: one name that is
/// gone refuses the whole clear, so a clear never lifts part of what its card shows.
#[test]
fn a_clear_lifts_exactly_the_holds_it_names() {
    let f = fixture();
    f.seed();
    hold(&f, HoldSource::Move, session("s_1"), "moved into lane docs");
    hold(&f, HoldSource::Force, session("s_1"), "asked a question");
    hold(&f, HoldSource::Force, owner(), "hands off");
    // One of three: the other two still hold the item.
    assert_eq!(
        clear(&f, &["force:session:s_1"]).unwrap(),
        ["force:session:s_1"]
    );
    assert_eq!(
        holds(&f),
        pairs(&[
            ("move", "moved into lane docs"),
            ("force:owner", "hands off")
        ])
    );
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "policy.loosened");
    let p = e.payload.to_value();
    assert_eq!(p["left"], 2, "{p}");
    assert_eq!(p["holds"].as_array().unwrap().len(), 1, "{p}");
    // A name that is gone: nothing is lifted, not even the hold that is there.
    let n = f.all_events().len();
    let e = clear(&f, &["move", "force:session:s_1"]).unwrap_err();
    assert!(
        matches!(
            e,
            Error::Precondition {
                reason: "changed",
                ..
            }
        ),
        "{e}"
    );
    assert_eq!(holds(&f).len(), 2);
    assert_eq!(f.all_events().len(), n);
    // Several at once: one event for both.
    assert_eq!(
        clear(&f, &["move", "force:owner", "move"]).unwrap(),
        ["move", "force:owner"]
    );
    assert!(holds(&f).is_empty());
    assert_eq!(f.all_events().len(), n + 1);
    assert_eq!(f.all_events().pop().unwrap().payload.to_value()["left"], 0);
    assert!(f.store.verify().wait().unwrap().is_empty());
}

/// Adds herd's hard-stop hold to `demo/a` for `head`; returns its reason, or `None` when
/// herd had made one for that head before.
fn hard_stop(f: &Fixture, reason: &'static str, head: &'static str) -> Option<String> {
    f.store
        .write(Origin::herdd(), move |tx| {
            let by = Origin::herdd().actor;
            let held = tx.hold_lit_at_head("demo/a", HoldSource::HardStop, &by, reason, head)?;
            Ok::<_, Error>(held.map(|(h, _)| h.reason))
        })
        .wait()
        .unwrap()
}

/// herd's hold for a hard stop is made once per head of the item's pull request. If it were
/// made again for the same head, the owner could never clear it until the next push; if a
/// new head did not make it again, a push that touched a hard-stop path after the owner
/// cleared the first one would reach a dark lane.
#[test]
fn a_hard_stop_holds_once_for_each_head() {
    let f = fixture();
    f.seed();
    let first = "example-org/app#12 changes .github/x.yml at aaa1111, a hard stop (.github/**)";
    assert_eq!(hard_stop(&f, first, "aaa1111").as_deref(), Some(first));
    assert_eq!(holds(&f), pairs(&[("hard_stop", first)]));
    // The event names the head and the source.
    let p = f.all_events().pop().unwrap().payload.to_value();
    assert_eq!(
        (&p["source"], &p["head"]),
        (&json!("hard_stop"), &json!("aaa1111"))
    );
    // The same head again: nothing, before and after the owner lifts the hold.
    assert_eq!(hard_stop(&f, first, "aaa1111"), None);
    assert_eq!(clear(&f, &["hard_stop"]).unwrap(), ["hard_stop"]);
    assert_eq!(hard_stop(&f, first, "aaa1111"), None);
    assert!(holds(&f).is_empty());
    // A new head holds the item again, and replaces the hold of the old head, not a force.
    hold(&f, HoldSource::Force, owner(), "hands off");
    let second = "example-org/app#12 changes .github/x.yml at bbb2222, a hard stop (.github/**)";
    assert_eq!(hard_stop(&f, second, "bbb2222").as_deref(), Some(second));
    let third = "example-org/app#12 changes main.tf at ccc3333, a hard stop (*.tf)";
    assert_eq!(hard_stop(&f, third, "ccc3333").as_deref(), Some(third));
    assert_eq!(
        holds(&f),
        pairs(&[("force:owner", "hands off"), ("hard_stop", third)])
    );
    assert!(f.store.verify().wait().unwrap().is_empty());
}

/// A live session of `demo/a` (or of no item) named `name`, bound to `terminal`; its id.
fn live_session(f: &Fixture, role: Role, item: Option<&str>, name: &str, terminal: &str) -> String {
    let mut new = NewSession::new("claude", Some(role));
    new.plan_id = Some("demo".into());
    new.item_id = item.map(str::to_string);
    new.name = Some(name.to_string());
    let terminal = terminal.to_string();
    f.store
        .write(Origin::herdd(), move |tx| {
            let s = tx.create_session(new)?;
            tx.bind_session(&s.id, &terminal, &format!("w1:{terminal}"), false)
        })
        .wait()
        .unwrap()
        .id
}

/// The owner's take over of a session forces its item Lit with a hold of the session's own,
/// and its hand back lifts that hold and no other. If a take over left the item to its lane's
/// switch, herd could run the item's other commands dark while the owner works in the pane;
/// if the hand back lifted more, it would undo the owner's own `lit.force` or the hold of
/// another session the owner still has. herd's own hold of a restored session forces nothing.
#[test]
fn a_take_over_forces_the_item_lit_until_its_hand_back() {
    let f = fixture();
    f.seed();
    let worker = live_session(&f, Role::Worker, Some("demo/a"), "w-a", "t1");
    let reviewer = live_session(&f, Role::Reviewer, Some("demo/a"), "r-a", "t2");
    let planner = live_session(&f, Role::Planner, None, "planner", "t3");
    let take = |id: &str, by: Actor, reason: Option<&'static str>| {
        let id = id.to_string();
        f.store
            .write(Origin::owner(), move |tx| {
                Ok::<_, Error>(matches!(
                    tx.take_over(&id, &by, reason)?,
                    TakeOver::Taken { .. }
                ))
            })
            .wait()
            .unwrap()
    };
    let back = |id: &str| {
        let id = id.to_string();
        f.store
            .write(Origin::owner(), move |tx| tx.hand_back(&id, None).map(drop))
            .wait()
            .unwrap()
    };

    assert!(take(&worker, owner(), Some("fixing the config by hand")));
    let mine = format!("takeover:{worker}");
    assert_eq!(
        holds(&f),
        pairs(&[(&mine, "w-a is taken over (fixing the config by hand)")])
    );
    // The take over, then the tightening that names its hold.
    let events = f.all_events();
    let n = events.len();
    assert_eq!(events[n - 2].kind, "session.taken_over");
    assert_eq!(events[n - 1].kind, "policy.tightened");
    let p = events[n - 1].payload.to_value();
    assert_eq!(
        (&p["what"], &p["source"], &p["hold"], &p["by"]),
        (
            &json!("lit"),
            &json!("takeover"),
            &json!(mine),
            &json!({"kind": "owner", "id": ""})
        )
    );
    // Taking it over again changes nothing.
    assert!(!take(&worker, owner(), Some("again")));
    assert_eq!(f.all_events().len(), n);
    // A second session of the item has a hold of its own; the owner's force is another.
    let local = Origin::local(Channel::Socket).actor;
    assert!(take(&reviewer, local, None));
    hold(&f, HoldSource::Force, owner(), "hands off");
    let theirs = format!("takeover:{reviewer}");
    assert_eq!(
        holds(&f),
        pairs(&[
            (&mine, "w-a is taken over (fixing the config by hand)"),
            (&theirs, "r-a is taken over"),
            ("force:owner", "hands off"),
        ])
    );
    // The hand back lifts its session's hold and no other.
    back(&worker);
    assert_eq!(
        holds(&f),
        pairs(&[(&theirs, "r-a is taken over"), ("force:owner", "hands off")])
    );
    let e = f.all_events().pop().unwrap();
    assert_eq!(e.kind, "policy.loosened");
    let p = e.payload.to_value();
    assert_eq!(
        (&p["holds"][0]["id"], &p["left"]),
        (&json!(mine), &json!(2))
    );
    // A hold the owner lifted by hand is not looked for: the hand back still runs.
    clear(&f, &[&theirs]).unwrap();
    let n = f.all_events().len();
    back(&reviewer);
    let after = f.all_events();
    assert_eq!(after.len(), n + 1);
    assert_eq!(after[n].kind, "session.handed_back");
    assert_eq!(holds(&f), pairs(&[("force:owner", "hands off")]));
    // A session with no item holds nothing; nor does herd's own hold of a restored session,
    // whose restart runs at the level the item's lane gives it.
    assert!(take(&planner, owner(), None));
    let w = worker.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.hold_restored(&w, "t1", "outside its sandbox").map(drop)
        })
        .wait()
        .unwrap();
    assert_eq!(holds(&f), pairs(&[("force:owner", "hands off")]));
    // No one else makes a hold of the take over's source.
    let e = f
        .store
        .write(Origin::herdd(), |tx| {
            tx.hold_lit("demo/a", HoldSource::Takeover, &owner(), "x")
        })
        .wait()
        .unwrap_err();
    assert!(matches!(e, Error::Invalid { .. }), "{e}");
    assert!(f.store.verify().wait().unwrap().is_empty());
}

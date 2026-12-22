//! The board's acts on the fake herdr: `pane.focus`,
//! `pane.reply`, `session.wake`, `nudge.continue`. Each runs only on a row herd started and
//! bound, types only through the gate, and refuses or holds otherwise with nothing sent to
//! the pane. The owner's `pane.focus` and the owner's `pane.move`, `pane.swap` and
//! `pane.resize` from the web also reach panes herd did not start, and nothing else does.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use herd_exec::gate::{self, Pass, Pre, Typed};
use herd_protocol::{
    Channel, CommandKind, CommandStatus, DoneRule, EventKind, IncidentKind, Role, SessionState,
};
use herd_store::model::{
    Decided, EventDraft, IncidentSource, NewCommand, NewItem, NewPlan, NewSession, Origin,
    SessionPatch, Subject,
};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const POINTER: &str = "herd: there is news for you. Run: herd events";

impl Fx {
    /// A message for the row's session, past its cursor: news (data.md section 6).
    async fn news(&self) {
        let sid = self.session.id.clone();
        self.store
            .write(Origin::owner(), move |tx| {
                tx.append_event(
                    EventDraft::new(EventKind::MessagePosted)
                        .subject(Subject::session(&sid))
                        .field("from", "owner")
                        .field("text", "look at the new spec"),
                )
                .map(drop)
            })
            .await
            .unwrap();
    }

    /// Opens a `session.blocked` incident of the row from `source`.
    async fn blocked(&self, source: IncidentSource, head: &str) {
        let (sid, head) = (self.session.id.clone(), head.to_string());
        self.store
            .write(Origin::herdd(), move |tx| {
                tx.open_incident(
                    IncidentKind::SessionBlocked,
                    &format!("session:{sid}"),
                    &head,
                    Subject::session(&sid),
                    source,
                )
                .map(drop)
            })
            .await
            .unwrap();
    }

    /// The row gets item `demo/a` (running) and an open `session.idle_stuck`; returns the
    /// incident id.
    async fn stuck(&self) -> i64 {
        let sid = self.session.id.clone();
        self.store
            .write(Origin::herdd(), move |tx| {
                tx.create_plan(
                    NewPlan::new("demo", "Demo"),
                    EventDraft::new(EventKind::PlanRegistered),
                )?;
                tx.create_item(NewItem::new("demo", "a", DoneRule::Manual))?;
                tx.update_session(
                    &sid,
                    SessionPatch {
                        item_id: Some(Some("demo/a".into())),
                        plan_id: Some(Some("demo".into())),
                        ..SessionPatch::default()
                    },
                    "test",
                )?;
                tx.start_item_run(&sid, None)?;
                let i = tx
                    .open_incident(
                        IncidentKind::SessionIdleStuck,
                        &format!("session:{sid}"),
                        "1",
                        Subject::session(&sid),
                        IncidentSource::Herd,
                    )?
                    .unwrap();
                Ok::<_, herd_store::Error>(i.id)
            })
            .await
            .unwrap()
    }

    fn prompt_texts(&self) -> Vec<String> {
        self.fake
            .requests()
            .iter()
            .filter(|r| r.method == "agent.prompt")
            .map(|r| r.params["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn focuses(&self) -> Vec<String> {
        self.fake
            .requests()
            .iter()
            .filter(|r| r.method == "pane.focus")
            .map(|r| r.params["pane_id"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn result(c: &herd_store::model::Command) -> serde_json::Value {
        c.result.as_ref().map(|r| r.to_value()).unwrap_or_default()
    }
}

// ------------------------------------------------------------------- pane.focus

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn focus_reaches_herds_own_pane_only_after_the_agent_is_confirmed() {
    let f = fx().await;
    f.fake.set_agent_status(&f.pane, AgentStatus::Done);
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_focus_000001",
            CommandKind::PaneFocus,
            json!({"session": sid}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Done, "{c:?}");
    assert_eq!(f.focuses(), vec![f.pane.clone()]);
    // herdr turns a done pane idle when it gets the focus; that is no turn end.
    assert_eq!(
        f.fake
            .client()
            .agent_get(&f.pane)
            .await
            .unwrap()
            .agent_status,
        AgentStatus::Idle
    );
    assert_eq!(f.prompts(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn focus_refuses_a_reused_pane_id_and_a_row_of_an_earlier_lifetime() {
    // A pane id reused by a pane of someone else's (another terminal): nothing is focused,
    // the row ends lost.
    let f = fx().await;
    f.rebind_to("t-from-an-earlier-lifetime").await;
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_focus_000003",
            CommandKind::PaneFocus,
            json!({"session": sid}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Failed, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("stale_binding"), "{c:?}");
    assert!(f.focuses().is_empty());
    assert_eq!(f.row().await.state, herd_protocol::SessionState::Lost);
    // A row bound before the herdr lifetime that answers, while herdr is within its
    // reconnect grace: not focused (`lifetime`).
    let f = fx().await;
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    f.access.settled.store(false, Ordering::SeqCst);
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_focus_000004",
            CommandKind::PaneFocus,
            json!({"session": sid}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Refused, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("lifetime"), "{c:?}");
    assert!(f.focuses().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn focus_after_a_herdd_restart_reaches_herds_pane_once_herdr_settles() {
    // herdd restarted with the same herdr: the row was bound before this connection. Once
    // herdr is outside the reconnect grace the binding is current, and the agent check
    // (terminal, name, kind) confirms herd's agent before the focus.
    let f = fx().await;
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_focus_000010",
            CommandKind::PaneFocus,
            json!({"session": sid}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Done, "{c:?}");
    assert_eq!(f.focuses(), vec![f.pane.clone()]);
    // The same, but another agent took the pane meanwhile: the agent check refuses it.
    let f = fx().await;
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    f.swap_agent(Some("mine"), "claude");
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_focus_000011",
            CommandKind::PaneFocus,
            json!({"session": sid}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_ne!(c.status, CommandStatus::Done, "{c:?}");
    assert!(f.focuses().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn focus_rechecks_the_row_after_intent() {
    // The row passes the act check at intent, then is re-bound `restored` (an agent herd did
    // not start) before the executor reads it again: nothing is focused.
    let f = fx().await;
    let (store, sid, pane, t) = (
        f.store.clone(),
        f.session.id.clone(),
        f.pane.clone(),
        f.terminal.clone(),
    );
    *f.access.on_client.lock().unwrap() = Some(Box::new(move || {
        store
            .write(Origin::herdd(), move |tx| {
                tx.end_session(&sid, herd_store::model::SessionEnd::Lost, "test")?;
                tx.bind_session(&sid, &t, &pane, true).map(drop)
            })
            .wait()
            .unwrap();
    }));
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_focus_000012",
            CommandKind::PaneFocus,
            json!({"session": sid}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert!(f.access.on_client.lock().unwrap().is_none(), "the hook ran");
    assert_eq!(c.status, CommandStatus::Failed, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("not_allowed"), "{c:?}");
    assert!(f.focuses().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offers_say_what_the_act_check_would_refuse() {
    let f = fx().await;
    let row = f.row().await;
    let o = f.exec.offers(vec![row.clone()]).await;
    let mine = &o[&row.id];
    assert!(mine.focusable, "{mine:?}");
    // The fixture's row has no harness session id: Restart would be refused.
    assert_eq!(
        mine.unavailable.get("session.restart").map(String::as_str),
        Some("no_harness_session"),
        "{mine:?}"
    );
    assert!(!mine.unavailable.contains_key("session.wake"), "{mine:?}");
    // Within the reconnect grace, a row bound before this connection is not focusable.
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    f.access.settled.store(false, Ordering::SeqCst);
    let o = f.exec.offers(vec![row.clone()]).await;
    assert!(!o[&row.id].focusable);
    assert_eq!(o[&row.id].focus_refused.as_deref(), Some("lifetime"));
    // A row started with a version herd has no tested composer for: no Wake, no Reply.
    let f = fx_with(CLAUDE, Some("9.9.9")).await;
    let row = f.row().await;
    let o = f.exec.offers(vec![row.clone()]).await;
    for k in ["session.wake", "pane.reply"] {
        assert_eq!(
            o[&row.id].unavailable.get(k).map(String::as_str),
            Some("no_composer"),
            "{k}: {o:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn focus_with_herdr_lost_or_paused_sends_nothing() {
    let f = fx().await;
    f.access.lost.store(true, Ordering::SeqCst);
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_focus_000006",
            CommandKind::PaneFocus,
            json!({"session": sid}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Failed, "{c:?}");
    assert!(f.focuses().is_empty());
    let f = fx().await;
    f.store
        .write(Origin::owner(), |tx| {
            tx.set_pause(true, Some("test")).map(drop)
        })
        .await
        .unwrap();
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_focus_000007",
            CommandKind::PaneFocus,
            json!({"session": sid}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_ne!(c.status, CommandStatus::Done, "{c:?}");
    assert!(f.focuses().is_empty());
}

// ------------------------------------------- pane.focus of a pane herd did not start

/// The private screen of the owner's pane in these tests.
const OWNERS_SCREEN: &str = "the owner's private screen";

impl Fx {
    /// A tab of the owner's in which an agent herd did not start runs (`mine`), with a
    /// private screen. Returns its pane and terminal.
    fn owners_pane(&self) -> (String, String) {
        self.fake.with_model(|m| {
            let (_, pane) = m.add_tab("w1", None).expect("a tab");
            assert!(m.add_agent(&pane, Some("mine"), "claude", AgentStatus::Idle));
            assert!(m.set_screen(&pane, OWNERS_SCREEN));
            let terminal = m
                .snapshot()
                .panes
                .items
                .iter()
                .find(|p| p.pane_id == pane)
                .map(|p| p.terminal_id.clone())
                .expect("the pane");
            (pane, terminal)
        })
    }

    /// The unmanaged row (no role) observation keeps for an agent herd did not start, bound
    /// to `pane` and `terminal` in this herdr lifetime.
    async fn unmanaged_row(&self, pane: &str, terminal: &str) -> String {
        let (p, t) = (pane.to_string(), terminal.to_string());
        self.store
            .write(Origin::herdd(), move |tx| {
                let mut new = NewSession::new("claude", None);
                new.name = Some("mine".into());
                let s = tx.create_session(new)?;
                tx.bind_session(&s.id, &t, &p, false)?;
                Ok::<_, herd_store::Error>(s.id)
            })
            .await
            .unwrap()
    }

    /// A session row of `role` (None: unmanaged), as a caller.
    async fn caller_row(&self, role: Option<Role>) -> String {
        self.store
            .write(Origin::herdd(), move |tx| {
                let s = tx.create_session(NewSession::new("claude", role))?;
                Ok::<_, herd_store::Error>(s.id)
            })
            .await
            .unwrap()
    }

    /// An approved `pane.focus` with `params`, stored as `origin` submitted it, with no
    /// subject (a `pane` names none).
    async fn focus_as(&self, origin: Origin, id: &str, params: Value) -> String {
        let cid = id.to_string();
        self.store
            .write(origin, move |tx| {
                tx.submit_command(
                    NewCommand::new(cid, CommandKind::PaneFocus, Decided::Approved)
                        .params(params)
                        .expires_at(now() + 60_000),
                )
                .map(drop)
            })
            .await
            .unwrap();
        id.to_string()
    }

    /// The methods of the requests after the first `from`.
    fn methods_since(&self, from: usize) -> Vec<String> {
        self.fake.requests()[from..]
            .iter()
            .map(|r| r.method.clone())
            .collect()
    }

    /// The fake's whole request log holds nothing but listings and `pane.focus`, and the
    /// owner's screen in `pane` is what the test put there.
    fn only_listings_and_focus(&self, pane: &str) {
        let other: Vec<String> = self
            .fake
            .requests()
            .iter()
            .filter(|r| !LISTING.contains(&r.method.as_str()) && r.method != "pane.focus")
            .map(|r| format!("{} {}", r.method, r.params))
            .collect();
        assert!(other.is_empty(), "requests beyond the focus: {other:?}");
        let screen = self.fake.with_model(|m| m.screen(pane).map(str::to_string));
        assert_eq!(screen.as_deref(), Some(OWNERS_SCREEN));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owner_focuses_a_pane_herd_did_not_start_with_that_one_request() {
    let f = fx().await;
    let (pane, terminal) = f.owners_pane();
    // By its herdr pane id, as the owner on the web: one check that the pane is there now
    // (`pane.get`, a listing), then that one `pane.focus`. Nothing is read or typed.
    let from = f.mark();
    let id = f
        .focus_as(Origin::owner(), "c_ffocus_000001", json!({"pane": pane}))
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Done, "{c:?}");
    assert_eq!(Fx::result(&c), json!({"pane": pane, "focused": true}));
    assert_eq!(f.methods_since(from), vec!["pane.get", "pane.focus"]);
    assert_eq!(f.focuses(), vec![pane.clone()]);
    // By the unmanaged row observation keeps for it, as the board names it: the same two
    // requests, and the row is left as it was.
    let row = f.unmanaged_row(&pane, &terminal).await;
    let from = f.mark();
    let id = f
        .focus_as(Origin::owner(), "c_ffocus_000002", json!({"session": row}))
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Done, "{c:?}");
    assert_eq!(
        Fx::result(&c),
        json!({"session": row, "pane": pane, "focused": true})
    );
    assert_eq!(f.methods_since(from), vec!["pane.get", "pane.focus"]);
    // A shell of the owner's (`local`, the CLI) may do the same, by pane and by row.
    for (i, params) in [json!({"pane": pane}), json!({"session": row})]
        .into_iter()
        .enumerate()
    {
        let from = f.mark();
        let id = f
            .focus_as(
                Origin::local(Channel::Socket),
                &format!("c_ffocus_00001{i}"),
                params,
            )
            .await;
        let c = f.run(&id).await;
        assert_eq!(c.status, CommandStatus::Done, "{c:?}");
        assert_eq!(f.methods_since(from), vec!["pane.get", "pane.focus"]);
    }
    assert_eq!(f.focuses(), vec![pane.clone(); 4]);
    let r = f.store.read({
        let row = row.clone();
        move |v| v.session(&row)
    });
    let r = r.await.unwrap().unwrap();
    assert_eq!((r.state, r.role), (SessionState::Live, None));
    f.only_listings_and_focus(&pane);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owner_focuses_a_restored_row_and_herd_still_never_reads_it() {
    // A row of herd's re-bound (restored) to an agent herd did not start: the owner may bring
    // its pane forward, nothing more. The row stays as it is.
    let f = fx().await;
    f.restore().await;
    let from = f.mark();
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_ffocus_000020",
            CommandKind::PaneFocus,
            json!({"session": sid}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Done, "{c:?}");
    assert_eq!(f.methods_since(from), vec!["pane.get", "pane.focus"]);
    assert_eq!(f.focuses(), vec![f.pane.clone()]);
    assert_eq!(f.row().await.state, SessionState::Live);
    // Every other act on it stays refused, for the owner too.
    for (i, (kind, params, rendered)) in [
        (
            CommandKind::PaneReply,
            json!({"session": sid, "text": "yes"}),
            None,
        ),
        (
            CommandKind::SessionWake,
            json!({"session": sid}),
            Some(POINTER),
        ),
        (
            CommandKind::NudgeContinue,
            json!({"session": sid}),
            Some("Carry on."),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let id = f
            .approved(&format!("c_ffocus_00002{}", i + 1), kind, params, rendered)
            .await;
        let c = f.run(&id).await;
        assert_eq!(c.status, CommandStatus::Refused, "{kind}: {c:?}");
    }
    assert_eq!(f.methods_since(from), vec!["pane.get", "pane.focus"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_session_rule_or_herdd_focuses_a_pane_herd_did_not_start() {
    let f = fx().await;
    let (pane, terminal) = f.owners_pane();
    let unmanaged = f.unmanaged_row(&pane, &terminal).await;
    // herd's own worker re-bound to an agent herd did not start.
    f.restore().await;
    let restored = f.session.id.clone();
    let mut callers = Vec::new();
    for role in [
        Role::Planner,
        Role::Worker,
        Role::Reviewer,
        Role::Desk,
        Role::Routine,
    ] {
        let s = f.caller_row(Some(role)).await;
        callers.push((
            role.as_str().to_string(),
            Origin::session(s, Channel::Socket),
        ));
    }
    // A command stored for a session row with no role (herdd derives such a caller as
    // `local` today; a stored one is refused all the same).
    callers.push((
        "session row with no role".into(),
        Origin::session(unmanaged.clone(), Channel::Socket),
    ));
    callers.push(("herdd".into(), Origin::herdd()));
    let from = f.mark();
    let mut n = 0;
    for (who, origin) in &callers {
        for params in [
            json!({"pane": pane}),
            json!({"session": unmanaged}),
            json!({"session": restored}),
        ] {
            n += 1;
            let id = f
                .focus_as(origin.clone(), &format!("c_ffocus_{n:06}9"), params.clone())
                .await;
            let c = f.run(&id).await;
            assert_eq!(c.status, CommandStatus::Refused, "{who} {params}: {c:?}");
            assert_eq!(c.reason.as_deref(), Some("not_allowed"), "{who}: {c:?}");
        }
    }
    // Nothing reached herdr, not even a listing.
    assert!(
        f.methods_since(from).is_empty(),
        "{:?}",
        f.methods_since(from)
    );
    f.only_listings_and_focus(&pane);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pane_herdr_no_longer_has_is_never_focused_and_nothing_is_guessed() {
    let f = fx().await;
    // A pane id herdr never had.
    let id = f
        .focus_as(
            Origin::owner(),
            "c_ffocus_000030",
            json!({"pane": "w9:p99"}),
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Failed, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("no_pane"), "{c:?}");
    // The owner's pane closed after the board listed it: by pane and by its row (which
    // observation has not ended yet), nothing is focused.
    let (pane, terminal) = f.owners_pane();
    let row = f.unmanaged_row(&pane, &terminal).await;
    f.fake.client().pane_close(&pane).await.unwrap();
    for (i, params) in [json!({"pane": pane}), json!({"session": row})]
        .into_iter()
        .enumerate()
    {
        let id = f
            .focus_as(Origin::owner(), &format!("c_ffocus_00003{}", i + 1), params)
            .await;
        let c = f.run(&id).await;
        assert_eq!(c.status, CommandStatus::Failed, "{c:?}");
        assert_eq!(c.reason.as_deref(), Some("no_pane"), "{c:?}");
    }
    // herdr gave the id to a new pane (another terminal): the row's pane is not that pane.
    f.fake.with_model(|m| {
        assert!(m.add_tab_reusing_pane_id("w1", &pane, None).is_some());
        assert!(m.set_screen(&pane, OWNERS_SCREEN));
    });
    let id = f
        .focus_as(Origin::owner(), "c_ffocus_000033", json!({"session": row}))
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Failed, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("stale_binding"), "{c:?}");
    // A row bound before the herdr lifetime that answers, while herdr is within its
    // reconnect grace: refused before herdr is asked.
    let (pane2, terminal2) = f.owners_pane();
    let row2 = f.unmanaged_row(&pane2, &terminal2).await;
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    f.access.settled.store(false, Ordering::SeqCst);
    let id = f
        .focus_as(Origin::owner(), "c_ffocus_000034", json!({"session": row2}))
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Refused, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("lifetime"), "{c:?}");
    assert!(f.focuses().is_empty(), "{:?}", f.focuses());
    // The `pane.close` above is the test's own.
    let other: Vec<String> = f
        .fake
        .requests()
        .iter()
        .filter(|r| !LISTING.contains(&r.method.as_str()) && r.method != "pane.close")
        .map(|r| format!("{} {}", r.method, r.params))
        .collect();
    assert!(other.is_empty(), "{other:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offers_open_pane_for_rows_herd_did_not_start() {
    let f = fx().await;
    let (pane, terminal) = f.owners_pane();
    let row = f.unmanaged_row(&pane, &terminal).await;
    let rows = f
        .store
        .read(|v| v.sessions(&herd_store::model::SessionFilter::default()))
        .await
        .unwrap();
    let o = f.exec.offers(rows.clone()).await;
    assert!(o[&row].focusable, "{o:?}");
    // Nothing else is offered for it: herd acts on it only to focus its pane.
    assert!(o[&row].unavailable.is_empty(), "{o:?}");
    // Within the reconnect grace it waits like herd's own rows.
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    f.access.settled.store(false, Ordering::SeqCst);
    let o = f.exec.offers(rows).await;
    assert!(!o[&row].focusable);
    assert_eq!(o[&row].focus_refused.as_deref(), Some("lifetime"));
    assert!(f
        .methods_since(0)
        .iter()
        .all(|m| LISTING.contains(&m.as_str())));
}

// ------------------------------------- pane.move, pane.swap, pane.resize from the board

impl Fx {
    /// A new tab of the owner's in workspace `ws` in which an agent herd did not start runs,
    /// with a private screen. Returns its tab and pane.
    fn owners_tab(&self, ws: &str) -> (String, String) {
        let ws = ws.to_string();
        self.fake.with_model(move |m| {
            let (tab, pane) = m.add_tab(&ws, None).expect("a tab");
            assert!(m.add_agent(&pane, None, "claude", AgentStatus::Idle));
            assert!(m.set_screen(&pane, OWNERS_SCREEN));
            (tab, pane)
        })
    }

    /// The tab herdr has `pane` in now.
    fn tab_of(&self, pane: &str) -> String {
        self.fake.with_model(|m| {
            m.snapshot()
                .panes
                .items
                .iter()
                .find(|p| p.pane_id == pane)
                .map(|p| p.tab_id.clone())
                .expect("the pane")
        })
    }

    /// An approved act of `kind` with `params`, stored as `origin` submitted it, with no
    /// subject (a pane names none).
    async fn arrange_as(
        &self,
        origin: Origin,
        id: &str,
        kind: CommandKind,
        params: Value,
    ) -> String {
        let cid = id.to_string();
        self.store
            .write(origin, move |tx| {
                tx.submit_command(
                    NewCommand::new(cid, kind, Decided::Approved)
                        .params(params)
                        .expires_at(now() + 60_000),
                )
                .map(drop)
            })
            .await
            .unwrap();
        id.to_string()
    }

    /// The fake's whole request log holds nothing but listings and the arrange calls, and
    /// the owner's screen in each of `panes` is what the test put there.
    fn only_listings_and_arranging(&self, panes: &[&str]) {
        let other: Vec<String> = self
            .fake
            .requests()
            .iter()
            .filter(|r| {
                !LISTING.contains(&r.method.as_str())
                    && !matches!(r.method.as_str(), "pane.move" | "pane.swap" | "pane.resize")
            })
            .map(|r| format!("{} {}", r.method, r.params))
            .collect();
        assert!(other.is_empty(), "requests beyond the arranging: {other:?}");
        for pane in panes {
            let screen = self.fake.with_model(|m| m.screen(pane).map(str::to_string));
            assert_eq!(screen.as_deref(), Some(OWNERS_SCREEN), "{pane}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owner_moves_swaps_and_resizes_panes_herd_did_not_start() {
    let f = fx().await;
    let (_, a) = f.owners_tab("w1");
    let (tab_b, b) = f.owners_tab("w1");
    let (_, c) = f.owners_tab("w1");
    // pane.move: `a` beside `b` in `b`'s tab. herdr is asked that both panes and the tab are
    // there now, then the one move (no focus).
    let from = f.mark();
    let id = f
        .arrange_as(
            Origin::owner(),
            "c_arrange_000001",
            CommandKind::PaneMove,
            json!({"pane": a, "tab": tab_b, "target": b, "split": "right", "ratio": 0.4}),
        )
        .await;
    let c1 = f.run(&id).await;
    assert_eq!(c1.status, CommandStatus::Done, "{c1:?}");
    assert_eq!(
        Fx::result(&c1),
        json!({"pane": a, "tab": tab_b, "changed": true})
    );
    assert_eq!(
        f.methods_since(from),
        vec!["pane.get", "pane.get", "tab.get", "pane.move"]
    );
    let sent = &f.fake.requests()[from + 3];
    assert_eq!(
        sent.params,
        json!({"pane_id": a, "focus": false, "destination": {"type": "tab", "tab_id": tab_b,
               "target_pane_id": b, "split": "right", "ratio": 0.4}})
    );
    assert_eq!(f.tab_of(&a), tab_b);
    // Without a target: herdr splits the tab's focused pane.
    let from = f.mark();
    let id = f
        .arrange_as(
            Origin::owner(),
            "c_arrange_000002",
            CommandKind::PaneMove,
            json!({"pane": c, "tab": tab_b, "split": "down"}),
        )
        .await;
    let c2 = f.run(&id).await;
    assert_eq!(c2.status, CommandStatus::Done, "{c2:?}");
    assert_eq!(
        f.methods_since(from),
        vec!["pane.get", "tab.get", "pane.move"]
    );
    assert_eq!(f.tab_of(&c), tab_b);
    // pane.swap: `a` and `b`, now in one tab.
    let from = f.mark();
    let id = f
        .arrange_as(
            Origin::owner(),
            "c_arrange_000003",
            CommandKind::PaneSwap,
            json!({"pane": a, "target": b}),
        )
        .await;
    let c3 = f.run(&id).await;
    assert_eq!(c3.status, CommandStatus::Done, "{c3:?}");
    assert_eq!(
        Fx::result(&c3),
        json!({"pane": a, "target": b, "changed": true})
    );
    assert_eq!(
        f.methods_since(from),
        vec!["pane.get", "pane.get", "pane.swap"]
    );
    assert_eq!(
        f.fake.requests()[from + 2].params,
        json!({"source_pane_id": a, "target_pane_id": b})
    );
    // pane.resize: the split next to `a`.
    let from = f.mark();
    let id = f
        .arrange_as(
            Origin::owner(),
            "c_arrange_000004",
            CommandKind::PaneResize,
            json!({"pane": a, "direction": "left", "amount": 0.1}),
        )
        .await;
    let c4 = f.run(&id).await;
    assert_eq!(c4.status, CommandStatus::Done, "{c4:?}");
    assert_eq!(
        Fx::result(&c4),
        json!({"pane": a, "direction": "left", "amount": 0.1, "changed": true})
    );
    assert_eq!(f.methods_since(from), vec!["pane.get", "pane.resize"]);
    assert_eq!(
        f.fake.requests()[from + 1].params,
        json!({"pane_id": a, "direction": "left", "amount": 0.1})
    );
    // A pane alone in its tab has no split to move: done, `changed: false`.
    let (_, alone) = f.owners_tab("w1");
    let id = f
        .arrange_as(
            Origin::owner(),
            "c_arrange_000005",
            CommandKind::PaneResize,
            json!({"pane": alone, "direction": "up", "amount": 0.2}),
        )
        .await;
    let c5 = f.run(&id).await;
    assert_eq!(c5.status, CommandStatus::Done, "{c5:?}");
    assert_eq!(Fx::result(&c5)["changed"], false);
    // Nothing was read from the panes, typed or closed, and no herd row changed.
    f.only_listings_and_arranging(&[&a, &b, &c, &alone]);
    assert_eq!(f.row().await.state, SessionState::Live);
    assert_eq!(f.prompts(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_session_local_caller_rule_or_herdd_moves_swaps_or_resizes_a_pane() {
    let f = fx().await;
    let (tab_a, a) = f.owners_tab("w1");
    let (_, b) = f.owners_tab("w1");
    let mut callers = vec![("local".to_string(), Origin::local(Channel::Socket))];
    for role in [
        Role::Planner,
        Role::Worker,
        Role::Reviewer,
        Role::Desk,
        Role::Routine,
    ] {
        let s = f.caller_row(Some(role)).await;
        callers.push((
            role.as_str().to_string(),
            Origin::session(s, Channel::Socket),
        ));
    }
    let unmanaged = f.caller_row(None).await;
    callers.push((
        "session row with no role".into(),
        Origin::session(unmanaged, Channel::Socket),
    ));
    callers.push(("rule".into(), Origin::rule("r_layout")));
    callers.push(("herdd".into(), Origin::herdd()));
    let own = f.pane.clone();
    let from = f.mark();
    let mut n = 0;
    for (who, origin) in &callers {
        // The owner's panes, and herd's own worker's pane: refused alike.
        for (kind, params) in [
            (
                CommandKind::PaneMove,
                json!({"pane": b, "tab": tab_a, "split": "right"}),
            ),
            (CommandKind::PaneSwap, json!({"pane": a, "target": b})),
            (
                CommandKind::PaneResize,
                json!({"pane": a, "direction": "left", "amount": 0.1}),
            ),
            (
                CommandKind::PaneResize,
                json!({"pane": own, "direction": "left", "amount": 0.1}),
            ),
        ] {
            n += 1;
            let id = f
                .arrange_as(
                    origin.clone(),
                    &format!("c_arrange_{n:05}9"),
                    kind,
                    params.clone(),
                )
                .await;
            let c = f.run(&id).await;
            assert_eq!(
                c.status,
                CommandStatus::Refused,
                "{who} {kind} {params}: {c:?}"
            );
            assert_eq!(c.reason.as_deref(), Some("not_allowed"), "{who}: {c:?}");
        }
    }
    // Nothing reached herdr, not even a listing.
    assert!(
        f.methods_since(from).is_empty(),
        "{:?}",
        f.methods_since(from)
    );
    assert_ne!(f.tab_of(&b), tab_a);
    f.only_listings_and_arranging(&[&a, &b]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_or_swap_herdr_cannot_make_as_asked_moves_nothing() {
    let f = fx().await;
    let (tab_a, a) = f.owners_tab("w1");
    let (tab_b, b) = f.owners_tab("w1");
    let other_ws = f.fake.with_model(|m| m.add_workspace("other"));
    let (tab_x, x) = f.owners_tab(&other_ws);
    let mut n = 0;
    let mut ends = |kind: CommandKind, params: Value| {
        n += 1;
        let id = format!("c_arrange_{n:05}7");
        let f = &f;
        async move {
            let from = f.mark();
            let id = f.arrange_as(Origin::owner(), &id, kind, params).await;
            let c = f.run(&id).await;
            (c, f.methods_since(from))
        }
    };
    // A pane id herdr does not have (never had, or closed after the board listed it): the
    // pane, or a target.
    for (kind, params) in [
        (
            CommandKind::PaneMove,
            json!({"pane": "w9:p99", "tab": tab_b, "split": "right"}),
        ),
        (
            CommandKind::PaneMove,
            json!({"pane": a, "tab": tab_b, "target": "w9:p99", "split": "right"}),
        ),
        (
            CommandKind::PaneSwap,
            json!({"pane": a, "target": "w9:p99"}),
        ),
        (
            CommandKind::PaneResize,
            json!({"pane": "w9:p99", "direction": "up", "amount": 0.1}),
        ),
    ] {
        let (c, sent) = ends(kind, params.clone()).await;
        assert_eq!(c.status, CommandStatus::Failed, "{params}: {c:?}");
        assert_eq!(c.reason.as_deref(), Some("no_pane"), "{params}: {c:?}");
        assert!(sent.iter().all(|m| m == "pane.get"), "{params}: {sent:?}");
    }
    // A tab herdr does not have.
    let (c, sent) = ends(
        CommandKind::PaneMove,
        json!({"pane": a, "tab": "w1:t99", "split": "right"}),
    )
    .await;
    assert_eq!(c.reason.as_deref(), Some("no_tab"), "{c:?}");
    assert_eq!(sent, vec!["pane.get", "tab.get"]);
    // Another workspace: herdr would give the pane a new id, so nothing is moved.
    let (c, sent) = ends(
        CommandKind::PaneMove,
        json!({"pane": a, "tab": tab_x, "split": "right"}),
    )
    .await;
    assert_eq!(c.status, CommandStatus::Failed, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("other_workspace"), "{c:?}");
    assert_eq!(sent, vec!["pane.get", "tab.get"]);
    // A target that is not a pane of the tab.
    let (c, sent) = ends(
        CommandKind::PaneMove,
        json!({"pane": a, "tab": tab_b, "target": x, "split": "right"}),
    )
    .await;
    assert_eq!(c.reason.as_deref(), Some("target_not_in_tab"), "{c:?}");
    assert_eq!(sent, vec!["pane.get", "pane.get", "tab.get"]);
    // The pane's own tab: herdr answers `changed: false` (`same_tab`).
    let (c, sent) = ends(
        CommandKind::PaneMove,
        json!({"pane": a, "tab": tab_a, "split": "right"}),
    )
    .await;
    assert_eq!(c.status, CommandStatus::Failed, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("same_tab"), "{c:?}");
    assert_eq!(sent, vec!["pane.get", "tab.get", "pane.move"]);
    // A swap across tabs, and of a pane with itself: herdr's reasons.
    for (params, reason) in [
        (json!({"pane": a, "target": b}), "cross_tab"),
        (json!({"pane": a, "target": a}), "same_pane"),
    ] {
        let (c, sent) = ends(CommandKind::PaneSwap, params.clone()).await;
        assert_eq!(c.status, CommandStatus::Failed, "{params}: {c:?}");
        assert_eq!(c.reason.as_deref(), Some(reason), "{params}: {c:?}");
        assert_eq!(sent, vec!["pane.get", "pane.get", "pane.swap"]);
    }
    // herdr in a zoomed tab: its reason, too.
    f.fake.script(
        "pane.move",
        herdr_client::fake::Reply::Result(json!({"type": "pane_move", "move_result": {
            "changed": false, "reason": "zoomed_tab", "previous_pane_id": a,
            "previous_workspace_id": "w1", "previous_tab_id": tab_a, "focused_pane_id": a}})),
    );
    let (c, _) = ends(
        CommandKind::PaneMove,
        json!({"pane": a, "tab": tab_b, "split": "down"}),
    )
    .await;
    assert_eq!(c.reason.as_deref(), Some("zoomed_tab"), "{c:?}");
    // Nothing moved, and nothing beyond listings and the calls above was sent.
    assert_eq!((f.tab_of(&a), f.tab_of(&b)), (tab_a, tab_b));
    f.only_listings_and_arranging(&[&a, &b, &x]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arranging_with_herdr_lost_or_another_herd_acting_sends_nothing() {
    let f = fx().await;
    let (_, a) = f.owners_tab("w1");
    let from = f.mark();
    f.access.readonly.store(true, Ordering::SeqCst);
    let id = f
        .arrange_as(
            Origin::owner(),
            "c_arrange_000101",
            CommandKind::PaneResize,
            json!({"pane": a, "direction": "up", "amount": 0.1}),
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Refused, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("herdr_readonly"), "{c:?}");
    f.access.readonly.store(false, Ordering::SeqCst);
    f.access.lost.store(true, Ordering::SeqCst);
    let id = f
        .arrange_as(
            Origin::owner(),
            "c_arrange_000102",
            CommandKind::PaneSwap,
            json!({"pane": a, "target": a}),
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Failed, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("herdr_unavailable"), "{c:?}");
    assert!(
        f.methods_since(from).is_empty(),
        "{:?}",
        f.methods_since(from)
    );
}

// ------------------------------------------------------------------- pane.reply

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_is_held_while_working_then_typed_once_when_the_pane_rests() {
    let f = fx().await;
    f.status(AgentStatus::Working);
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_reply_000001",
            CommandKind::PaneReply,
            json!({"session": sid, "text": "yes, use the second file"}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Approved, "held: {c:?}");
    assert_eq!(f.prompts(), 0);
    f.status(AgentStatus::Idle);
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Done, "{c:?}");
    assert_eq!(
        f.prompt_texts(),
        vec!["yes, use the second file".to_string()]
    );
    // A second run of a finished command types nothing.
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Done);
    assert_eq!(f.prompts(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_never_passes_a_permission_report_or_herdr_blocked() {
    // A permission request from herd's own hook: held, nothing typed.
    let f = fx().await;
    f.blocked(IncidentSource::Report, "1").await;
    assert!(
        matches!(gate::precheck_for(&f.exec, &f.session, Pass::PastAsk).await, Pre::Held(w) if w.contains("blocked"))
    );
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_reply_000002",
            CommandKind::PaneReply,
            json!({"session": sid, "text": "go"}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Approved, "{c:?}");
    assert_eq!(f.prompts(), 0);
    // A question from `herd ask` opened after a permission report does not hide it: the
    // report stays.
    f.blocked(IncidentSource::Ask, "2").await;
    assert!(matches!(
        gate::type_once_for(&f.exec, &f.session, "go", Pass::PastAsk).await,
        Typed::Held(_)
    ));
    assert_eq!(f.prompts(), 0);
    // herdr says blocked (a prompt herdr sees): held.
    let f = fx().await;
    f.status(AgentStatus::Blocked);
    assert!(matches!(
        gate::type_once_for(&f.exec, &f.session, "go", Pass::PastAsk).await,
        Typed::Held(_)
    ));
    assert_eq!(f.prompts(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_permission_report_after_a_question_takes_it_over() {
    // The agent asked with `herd ask`, then its hook reports a permission request: the one
    // open incident becomes a report, and a reply no longer passes.
    let f = fx().await;
    f.blocked(IncidentSource::Ask, "1").await;
    f.blocked(IncidentSource::Report, "2").await;
    let r = gate::type_once_for(&f.exec, &f.session, "yes", Pass::PastAsk).await;
    assert!(
        matches!(&r, Typed::Held(w) if w.contains("blocked")),
        "{r:?}"
    );
    assert_eq!(f.prompts(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_passes_a_herd_ask_question_but_never_the_plan_dialog() {
    // `herd ask`: the agent rests with an empty composer, waiting for the answer. A reply
    // may pass the question; a nudge (strict) may not.
    let f = fx().await;
    f.blocked(IncidentSource::Ask, "1").await;
    assert!(matches!(
        gate::type_once(&f.exec, &f.session, "nudge").await,
        Typed::Held(w) if w.contains("blocked")
    ));
    // Claude's plan dialog: herdr shows it `done`, the screen is the dialog. Typing would
    // approve the plan: held on the composer check.
    f.status(AgentStatus::Done);
    f.screen("plan-dialog");
    let r = gate::type_once_for(&f.exec, &f.session, "yes", Pass::PastAsk).await;
    assert!(
        matches!(&r, Typed::Held(w) if w.contains("composer")),
        "{r:?}"
    );
    assert_eq!(f.prompts(), 0);
    // A question report from the harness's own tool (source report) refuses too.
    let g = fx().await;
    g.blocked(IncidentSource::Report, "1").await;
    assert!(matches!(
        gate::type_once_for(&g.exec, &g.session, "yes", Pass::PastAsk).await,
        Typed::Held(_)
    ));
    // Back to the empty composer: typed once.
    f.screen("idle-empty");
    f.status(AgentStatus::Idle);
    assert_eq!(
        gate::type_once_for(&f.exec, &f.session, "yes", Pass::PastAsk).await,
        Typed::Typed
    );
    assert_eq!(f.prompts(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_to_a_restored_row_or_with_herdr_lost_types_nothing() {
    let f = fx().await;
    f.restore().await;
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_reply_000003",
            CommandKind::PaneReply,
            json!({"session": sid, "text": "go"}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Refused, "{c:?}");
    let f = fx().await;
    f.access.lost.store(true, Ordering::SeqCst);
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_reply_000004",
            CommandKind::PaneReply,
            json!({"session": sid, "text": "go"}),
            None,
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(
        c.status,
        CommandStatus::Approved,
        "held while herdr is gone: {c:?}"
    );
    assert_eq!(f.prompts(), 0);
}

// ---------------------------------------------------------------- session.wake

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wake_types_the_pointer_line_once_and_merges_a_second() {
    let f = fx().await;
    f.news().await;
    let sid = f.session.id.clone();
    let first = f
        .approved(
            "c_wake_0000001",
            CommandKind::SessionWake,
            json!({"session": sid}),
            Some(POINTER),
        )
        .await;
    let second = f
        .approved(
            "c_wake_0000002",
            CommandKind::SessionWake,
            json!({"session": sid}),
            Some(POINTER),
        )
        .await;
    let c = f.run(&first).await;
    assert_eq!(c.status, CommandStatus::Done, "{c:?}");
    assert_eq!(Fx::result(&c)["typed"], true);
    assert_eq!(f.prompt_texts(), vec![POINTER.to_string()]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let c = f.run(&second).await;
    assert_eq!(c.status, CommandStatus::Done, "{c:?}");
    assert_eq!(Fx::result(&c)["merged_into"], first);
    assert_eq!(f.prompts(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wake_whose_news_was_read_ends_already_read() {
    let f = fx().await;
    f.news().await;
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_wake_0000003",
            CommandKind::SessionWake,
            json!({"session": sid.clone()}),
            Some(POINTER),
        )
        .await;
    // The session reads its news (its cursor moves to the head) before the wake runs.
    let s2 = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            let head = tx.head()?;
            tx.save_cursor(&s2, &head)
        })
        .await
        .unwrap();
    let c = f.run(&id).await;
    // The act check at intent finds no news: refused, or done with already_read when the
    // news went between intent and typing; never typed.
    assert!(
        c.status == CommandStatus::Refused
            || (c.status == CommandStatus::Done && Fx::result(&c)["already_read"] == true),
        "{c:?}"
    );
    assert_eq!(f.prompts(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wake_is_held_while_working_and_passes_a_herd_ask_question() {
    let f = fx().await;
    f.news().await;
    f.status(AgentStatus::Working);
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_wake_0000004",
            CommandKind::SessionWake,
            json!({"session": sid}),
            Some(POINTER),
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Approved, "{c:?}");
    assert_eq!(f.prompts(), 0);
    // The agent asked with `herd ask` and rests: the message sent after the question
    // reaches it.
    f.blocked(IncidentSource::Ask, "1").await;
    f.status(AgentStatus::Idle);
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Done, "{c:?}");
    assert_eq!(f.prompts(), 1);
}

// --------------------------------------------------------------------- nudges

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_nudge_types_its_template_and_never_passes_any_blocked() {
    let f = fx().await;
    let incident = f.stuck().await;
    let sid = f.session.id.clone();
    // An open `herd ask` question: a nudge never passes it.
    f.blocked(IncidentSource::Ask, "1").await;
    let id = f
        .approved(
            "c_nudge_000001",
            CommandKind::NudgeContinue,
            json!({"session": sid, "incident": incident}),
            Some("Continue with demo/a. If you are stuck, tell the owner with herd ask and say what you need."),
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Approved, "held: {c:?}");
    assert_eq!(f.prompts(), 0);
    // The question is answered (a turn ran): the nudge goes in once.
    let s2 = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            for i in tx.incidents_of(None, Some(&s2))? {
                if i.kind == IncidentKind::SessionBlocked.as_str() && i.closed_at.is_none() {
                    tx.close_incident(i.id)?;
                }
            }
            Ok::<_, herd_store::Error>(())
        })
        .await
        .unwrap();
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Done, "{c:?}");
    assert!(f.prompt_texts()[0].starts_with("Continue with demo/a."));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_nudge_whose_incident_closed_before_intent_types_nothing() {
    let f = fx().await;
    let incident = f.stuck().await;
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_nudge_000002",
            CommandKind::NudgeContinue,
            json!({"session": sid, "incident": incident}),
            Some("Continue with demo/a."),
        )
        .await;
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.close_incident(incident).map(drop)
        })
        .await
        .unwrap();
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Refused, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("incident"), "{c:?}");
    assert_eq!(f.prompts(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_nudge_into_an_untested_version_is_refused_no_composer() {
    let f = fx_with("2.1.300", None).await;
    let incident = f.stuck().await;
    let sid = f.session.id.clone();
    let id = f
        .approved(
            "c_nudge_000003",
            CommandKind::NudgeContinue,
            json!({"session": sid, "incident": incident}),
            Some("Continue with demo/a."),
        )
        .await;
    let c = f.run(&id).await;
    assert_eq!(c.status, CommandStatus::Refused, "{c:?}");
    assert_eq!(c.reason.as_deref(), Some("no_composer"), "{c:?}");
    assert_eq!(f.prompts(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_in_a_mode_the_manifest_does_not_offer_is_refused_with_the_offered_modes() {
    // The built-in Codex manifest offers `unattended` only. The owner on the web passes
    // the profile's cap, so only the manifest refuses.
    let f = fx().await;
    f.store
        .write(Origin::herdd(), |tx| {
            tx.create_plan(
                NewPlan::new("demo", "Demo"),
                EventDraft::new(EventKind::PlanRegistered),
            )?;
            tx.create_item(NewItem::new("demo", "s", DoneRule::Manual))
                .map(drop)
        })
        .await
        .unwrap();
    let owner = herd_protocol::act::CheckCaller {
        actor: herd_protocol::ActorKind::Owner,
        session: None,
        role: None,
        owner_web: true,
        rule: None,
    };
    let check = |harness: &str, perm: &str| {
        let params = json!({"role": "worker", "item": "demo/s", "harness": harness, "perm": perm});
        let params = params.as_object().unwrap().clone();
        let (exec, owner) = (f.exec.clone(), owner.clone());
        async move {
            exec.check(CommandKind::SessionStart, &params, &owner, None)
                .await
        }
    };
    for perm in ["ask", "reviewed"] {
        let r = check("codex", perm).await;
        let want = format!(
            "the codex manifest does not offer permission mode {perm} for role worker; it offers: unattended"
        );
        assert!(
            matches!(&r, Err(x) if x.reason == "not_allowed" && x.stored && x.message == want),
            "{perm}: {r:?}"
        );
    }
    assert!(check("codex", "unattended").await.is_ok());
    // Claude keeps every mode.
    for perm in ["ask", "reviewed", "unattended"] {
        assert!(check("claude", perm).await.is_ok(), "claude {perm}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rule_may_start_only_role_routine() {
    // wire.md section 8: a rule's session.start is for role routine only. rules.toml
    // validation says so too; the act check holds it for any params a rule files.
    let f = fx().await;
    let rule = herd_protocol::act::CheckCaller {
        actor: herd_protocol::ActorKind::Rule,
        session: None,
        role: None,
        owner_web: false,
        rule: Some("check".into()),
    };
    let params = json!({"role": "desk"}).as_object().unwrap().clone();
    let r = f
        .exec
        .check(CommandKind::SessionStart, &params, &rule, None)
        .await;
    assert!(
        matches!(&r, Err(x) if x.reason == "not_allowed" && x.message == "a rule may start only role routine"),
        "{r:?}"
    );
}

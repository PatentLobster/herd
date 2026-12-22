//! `session.close` on the fake herdr, from an approved command to its end (harness.md
//! section 3 "Closing"): every way the command can end, and above all the
//! cases where it must close nothing.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use herd_protocol::SessionState;
use herdr_client::fake::{PromptPlan, Reply};
use herdr_client::AgentStatus;

fn result_of(c: &herd_store::model::Command) -> serde_json::Value {
    c.result
        .as_ref()
        .map(|r| r.to_value())
        .unwrap_or(serde_json::Value::Null)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clean_close_types_the_exit_line_once_and_ends_the_row() {
    let f = fx().await;
    let id = f.approved_close("c_01JCLOSECLEAN000000000001", false).await;
    let c = f.run(&id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(result_of(&c)["forced"], false);
    assert_eq!(f.prompts(), 1);
    assert_eq!(f.count("pane.close"), 1);
    assert_eq!(f.row().await.state, SessionState::Exited);
    // The lock map does not grow by one entry per session for ever: the next lock taken
    // (here by a close of another session id) drops the entries nobody holds.
    assert_eq!(f.exec.typing_locks(), 1);
    let other = f
        .approved_close_of(
            "c_01JCLOSEOTHERSESSION00001",
            "s_01JNOSUCHSESSION0000000001",
        )
        .await;
    f.run(&other).await;
    assert_eq!(f.exec.typing_locks(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forced_close_in_the_grace_of_a_later_herdr_lifetime_closes_nothing() {
    // A report-blocked or forced close approved right after a herdr restart: the row still
    // holds the pane id of the earlier lifetime, which herdr may have given to another pane
    // (the owner's own agent). Nothing is closed.
    let f = fx().await;
    f.access.settled.store(false, Ordering::SeqCst);
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    let id = f.approved_close("c_01JCLOSEGRACE000000000001", true).await;
    let c = f.run(&id).await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("stale_binding")),
        "{c:?}"
    );
    assert_eq!(f.count("pane.close"), 0);
    assert_eq!(f.prompts(), 0);
    assert_eq!(f.row().await.state, SessionState::Live);
    assert!(f
        .notices()
        .await
        .iter()
        .any(|n| n.contains("closed nothing")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forced_close_of_a_pane_that_holds_another_terminal_closes_nothing() {
    let f = fx().await;
    f.rebind_to("t-from-an-earlier-lifetime").await;
    let id = f.approved_close("c_01JCLOSEOTHER000000000001", true).await;
    let c = f.run(&id).await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("stale_binding")),
        "{c:?}"
    );
    assert!(result_of(&c)["why"]
        .as_str()
        .is_some_and(|w| w.contains(&f.terminal)));
    assert_eq!(f.count("pane.close"), 0);
    // herd's agent is not in that pane: the row ends lost, with a notice.
    assert_eq!(f.row().await.state, SessionState::Lost);
    assert!(f
        .notices()
        .await
        .iter()
        .any(|n| n.contains("no longer reads")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forced_close_in_the_grace_of_the_lifetime_that_bound_the_row_closes_it() {
    // The binding is from the herdr that answers: the grace does not stop the close.
    let f = fx().await;
    f.access.settled.store(false, Ordering::SeqCst);
    *f.access.since.lock().unwrap() = Some(f.session.bound_at.unwrap());
    let id = f.approved_close("c_01JCLOSEFRESH000000000001", true).await;
    let c = f.run(&id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(result_of(&c)["forced"], true);
    assert_eq!(f.count("pane.close"), 1);
    assert_eq!(f.row().await.state, SessionState::Exited);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_pane_of_a_row_bound_before_this_lifetime_is_not_closed() {
    // The agent is gone and herdr answers the pane with no agent: whose shell that is
    // cannot be told for a binding of an earlier lifetime, even outside the grace.
    let f = fx().await;
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    let pane = f.pane.clone();
    f.fake.with_model(move |m| m.exit_agent(&pane));
    let id = f.approved_close("c_01JCLOSEEMPTY000000000001", true).await;
    let c = f.run(&id).await;
    assert_eq!(c.reason.as_deref(), Some("stale_binding"), "{c:?}");
    assert_eq!(f.count("pane.close"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_pane_that_holds_another_terminal_is_not_closed() {
    // The agent left and the row was bound in this herdr lifetime, but the pane id now
    // holds another terminal (the pane was closed and the id given to a new pane): not the
    // session's pane.
    let f = fx().await;
    let pane = f.pane.clone();
    f.fake.with_model(move |m| m.exit_agent(&pane));
    f.rebind_to("t-of-the-closed-pane").await;
    let from = f.mark();
    let id = f.approved_close("c_01JCLOSEEMPTYOTHER0000001", true).await;
    let c = f.run(&id).await;
    assert_eq!(c.reason.as_deref(), Some("stale_binding"), "{c:?}");
    assert_eq!(f.touched(&f.pane, from), Vec::<String>::new());
    // The pane still holds the session's terminal: herd's own shell, closed.
    let g = fx().await;
    let pane = g.pane.clone();
    g.fake.with_model(move |m| m.exit_agent(&pane));
    let id = g.approved_close("c_01JCLOSEEMPTYOWN000000001", true).await;
    let c = g.run(&id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(g.count("pane.close"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forced_close_of_another_agent_in_the_sessions_terminal_closes_nothing() {
    // herd's agent exited and another agent runs in herd's pane, in the same terminal.
    let f = fx().await;
    f.swap_agent(None, "claude");
    let from = f.mark();
    let id = f.approved_close("c_01JCLOSESWAPPED0000000001", true).await;
    let c = f.run(&id).await;
    assert_eq!(c.reason.as_deref(), Some("stale_binding"), "{c:?}");
    assert!(result_of(&c)["why"]
        .as_str()
        .is_some_and(|w| w.contains("another agent")));
    assert_eq!(f.touched(&f.pane, from), Vec::<String>::new());
    // herd's agent is not in that pane: the row ends lost, with a notice.
    assert_eq!(f.row().await.state, SessionState::Lost);
    assert!(f
        .notices()
        .await
        .iter()
        .any(|n| n.contains("no longer reads")));
    // Unforced: the gate sees the other agent before any read, ends the row and holds the
    // command; it then ends without touching the pane.
    let g = fx().await;
    g.swap_agent(None, "claude");
    let from = g.mark();
    let id = g.approved_close("c_01JCLOSESWAPPED0000000002", false).await;
    let c = g.run(&id).await;
    assert_ne!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(g.row().await.state, SessionState::Lost);
    let c = g.run(&id).await;
    assert_ne!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(g.touched(&g.pane, from), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_binding_restored_while_the_exit_line_waits_closes_nothing() {
    // The exit line is typed, the agent stays listed; while herd waits for it to leave, the
    // row is re-bound `restored` (order 2c after a herdd restart). The pane.close that the
    // timeout would send is checked again on the fresh row: herd did not start that agent.
    let f = fx().await;
    let agent = f.fake.client().agent_get(&f.pane).await.unwrap();
    f.fake.script(
        "agent.prompt",
        Reply::Result(serde_json::json!({"type": "agent_prompted", "agent": agent})),
    );
    let id = f.approved_close("c_01JCLOSERESTOREDLATE00001", false).await;
    f.exec.run(&id);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while f.prompts() == 0 {
        assert!(std::time::Instant::now() < deadline, "no exit line typed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    f.restore().await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    f.exec.settled().await;
    let c = f.command(&id).await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("stale_binding")),
        "{c:?}"
    );
    assert!(result_of(&c)["why"]
        .as_str()
        .is_some_and(|w| w.contains("restored")));
    assert_eq!(f.count("pane.close"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forced_close_of_a_starting_row_closes_nothing() {
    // A starting row with a pane (restarted in place, or a start that got no answer) has no
    // terminal: nothing tells whose agent the pane holds now.
    let f = fx().await;
    let sid = f.session.id.clone();
    f.store
        .write(herd_store::model::Origin::herdd(), move |tx| {
            tx.restart_session(&sid, herd_store::model::Restart::Restart, None, None)
                .map(drop)
        })
        .await
        .unwrap();
    let from = f.mark();
    let id = f.approved_close("c_01JCLOSESTARTINGROW000001", true).await;
    let c = f.run(&id).await;
    assert_eq!(c.reason.as_deref(), Some("stale_binding"), "{c:?}");
    assert_eq!(f.touched(&f.pane, from), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approved_close_reads_nothing_when_its_intent_would_not_go_ahead() {
    // A close approved earlier (persisted, found again by a rescan) whose act check now
    // refuses it: another herd instance acts on this herdr. The intent refuses it,
    // and nothing is read from herdr before that.
    let f = fx().await;
    let id = f.approved_close("c_01JCLOSEREADONLY000000001", false).await;
    f.access.readonly.store(true, Ordering::SeqCst);
    let from = f.mark();
    let c = f.run(&id).await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("refused", Some("herdr_readonly")),
        "{c:?}"
    );
    assert_eq!(f.touched(&f.pane, from), Vec::<String>::new());
    assert_eq!(f.count("agent.get"), 1, "only the fixture's own agent.get");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_whose_herdr_turns_readonly_after_its_checks_changes_nothing() {
    // Another herd instance starts acting on this herdr after the close's checks were
    // prepared (they still say "not readonly", so the intent goes ahead): the run checks
    // again before anything that changes herdr, and neither types nor closes.
    for force in [false, true] {
        let f = fx().await;
        let id = f
            .approved_close(
                &format!("c_01JCLOSELATEREADONLY00000{}", force as u8),
                force,
            )
            .await;
        let access = f.access.clone();
        *f.versions.on_probe.lock().unwrap() = Some(Box::new(move || {
            access.readonly.store(true, Ordering::SeqCst);
        }));
        let c = f.run(&id).await;
        assert_eq!(
            (c.status.as_str(), c.reason.as_deref()),
            ("failed", Some("herdr_readonly")),
            "{c:?}"
        );
        assert_eq!(f.prompts(), 0);
        assert_eq!(f.count("pane.close"), 0);
        assert_eq!(f.row().await.state, SessionState::Live);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_pane_close_leaves_the_session_as_it_is() {
    // herdr refuses pane.close: the command is failed with herdr's code, the row stays
    // live (the agent is still listed), nothing claims the session exited.
    let f = fx().await;
    f.fake
        .script("pane.close", Reply::error("internal_error", "boom"));
    let id = f.approved_close("c_01JCLOSEREFUSED0000000001", true).await;
    let c = f.run(&id).await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("pane_close")),
        "{c:?}"
    );
    assert_eq!(result_of(&c)["herdr"], "internal_error");
    assert_eq!(f.row().await.state, SessionState::Live);
    assert!(f.fake.client().agent_get(&f.pane).await.is_ok());
    // No answer to pane.close: unknown, never retried, the row as it was.
    let g = fx().await;
    g.fake.script("pane.close", Reply::Close);
    let id = g.approved_close("c_01JCLOSENOANSWER000000001", true).await;
    let c = g.run(&id).await;
    assert_eq!(c.status.as_str(), "unknown", "{c:?}");
    assert_eq!(g.count("pane.close"), 1);
    assert_eq!(g.row().await.state, SessionState::Live);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_answer_to_the_exit_line_ends_unknown_and_closes_nothing() {
    let f = fx().await;
    f.fake.on_agent_prompt(PromptPlan::DropConnection);
    let id = f.approved_close("c_01JCLOSEUNKNOWN0000000001", false).await;
    let c = f.run(&id).await;
    assert_eq!(c.status.as_str(), "unknown", "{c:?}");
    assert_eq!(f.prompts(), 1);
    assert_eq!(f.count("pane.close"), 0, "no second side effect");
    assert_eq!(f.row().await.state, SessionState::Live);
    assert!(f.notices().await.iter().any(|n| n.contains(&id)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pane_that_gets_busy_after_the_precheck_is_neither_typed_into_nor_closed() {
    // A turn starts after the precheck (before intent), while typing reads the composer
    // (after it): the close ends failed `busy`; it never closes the pane over a running turn.
    let f = fx().await;
    let fake = f.fake.clone();
    let pane = f.pane.clone();
    *f.composer.after_check.lock().unwrap() = Some(Box::new(move |n| {
        if n == 2 {
            fake.set_agent_status(&pane, AgentStatus::Working);
        }
    }));
    let id = f.approved_close("c_01JCLOSEBUSY0000000000001", false).await;
    let c = f.run(&id).await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("busy")),
        "{c:?}"
    );
    assert_eq!(f.prompts(), 0);
    assert_eq!(f.count("pane.close"), 0);
    assert_eq!(f.row().await.state, SessionState::Live);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_still_listed_after_the_timeout_is_closed_forced() {
    // herdr takes the exit line, but the agent does not leave within exit_timeout_ms: the
    // pane is closed (after the target check), forced.
    let f = fx().await;
    let id = f.approved_close("c_01JCLOSESTILL000000000001", false).await;
    let agent = f.fake.client().agent_get(&f.pane).await.unwrap();
    f.fake.script(
        "agent.prompt",
        Reply::Result(serde_json::json!({"type": "agent_prompted", "agent": agent})),
    );
    let c = f.run(&id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(result_of(&c)["forced"], true);
    assert_eq!(f.prompts(), 1);
    assert_eq!(f.count("pane.close"), 1);
    assert_eq!(f.row().await.state, SessionState::Exited);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_closes_of_one_session_type_one_exit_line() {
    // T4: one typing step per session at a time. Each composer check is slow, so two
    // closes running side by side would both find the composer empty and both type.
    let f = fx().await;
    *f.composer.delay.lock().unwrap() = Duration::from_millis(150);
    let a = f.approved_close("c_01JCLOSETWOA0000000000001", false).await;
    let b = f.approved_close("c_01JCLOSETWOB0000000000001", false).await;
    f.exec.run(&a);
    f.exec.run(&b);
    tokio::time::sleep(Duration::from_millis(50)).await;
    f.exec.settled().await;
    assert_eq!(f.prompts(), 1, "one exit line");
    let (ca, cb) = (f.command(&a).await, f.command(&b).await);
    let statuses = [ca.status.as_str(), cb.status.as_str()];
    assert!(statuses.contains(&"done"), "{ca:?} {cb:?}");
    assert_eq!(f.row().await.state, SessionState::Exited);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_starting_row_without_a_role_is_refused_at_submit() {
    // A row herd did not start (no role) that is `starting` with a pane: a forced close
    // passes the store's precondition, and only the role check refuses it.
    let f = fx().await;
    let rows = f
        .store
        .write(herd_store::model::Origin::herdd(), |tx| {
            let mut ids = Vec::new();
            for role in [None, Some(herd_protocol::Role::Worker)] {
                let mut new = herd_store::model::NewSession::new("claude", role);
                new.name = Some("demo-z".into());
                let s = tx.create_session(new)?;
                tx.place_session(&s.id, "w1:p9", "t9", "test")?;
                ids.push(s.id);
            }
            Ok::<_, herd_store::Error>(ids)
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
    let check = |sid: String| {
        let params = serde_json::json!({"session": sid, "force": true});
        let params = params.as_object().unwrap().clone();
        let (exec, owner) = (f.exec.clone(), owner.clone());
        async move {
            exec.check(
                herd_protocol::CommandKind::SessionClose,
                &params,
                &owner,
                None,
            )
            .await
        }
    };
    let r = check(rows[0].clone()).await;
    assert!(
        matches!(&r, Err(x) if x.reason == "not_allowed" && x.message.contains("no role")),
        "{r:?}"
    );
    // The same row with a role passes the check (the executor's own checks still close
    // nothing of a starting row).
    assert!(check(rows[1].clone()).await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clean_close_ends_exited_while_herdr_lists_the_leaving_agent_with_no_kind() {
    // Codex 0.154.0 under herdr 0.9.5: after the exit
    // line herdr lists the agent with its name and no kind, then not at all. The close waits
    // for that and ends the row `exited`, closing the leftover shell pane.
    let f = fx().await;
    f.fake.set_kind_lag(herdr_client::fake::KindLag {
        at_start: Duration::ZERO,
        at_exit: Duration::from_millis(600),
    });
    let id = f.approved_close("c_01JCLOSENOKIND00000000001", false).await;
    let c = f.run(&id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(result_of(&c)["forced"], false);
    assert_eq!(f.prompts(), 1);
    assert_eq!(f.count("pane.close"), 1);
    assert_eq!(f.row().await.state, SessionState::Exited);
    assert!(f.notices().await.is_empty(), "{:?}", f.notices().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forced_close_of_herds_agent_listed_with_no_kind_closes_its_pane() {
    // The agent did not leave in time and herdr still lists it with no kind: it is herd's
    // agent, so the forced close closes its pane. Another name with no kind is not.
    let f = fx().await;
    let p = f.pane.clone();
    f.fake
        .with_model(move |m| m.set_agent_kind_reported(&p, false));
    let id = f.approved_close("c_01JCLOSENOKINDFORCED00001", true).await;
    let c = f.run(&id).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(f.count("pane.close"), 1);
    assert_eq!(f.row().await.state, SessionState::Exited);
    let f = fx().await;
    f.swap_agent(Some("mine"), "claude");
    let p = f.pane.clone();
    f.fake
        .with_model(move |m| m.set_agent_kind_reported(&p, false));
    let id = f.approved_close("c_01JCLOSENOKINDFOREIGN0001", true).await;
    let c = f.run(&id).await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("stale_binding")),
        "{c:?}"
    );
    assert_eq!(f.count("pane.close"), 0);
    assert_eq!(f.row().await.state, SessionState::Lost);
}

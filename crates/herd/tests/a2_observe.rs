//! Story step 2: observation.

mod common;

use std::time::{Duration, Instant};

use common::*;
use herdd::HerdrView;
use herdr_client::fake::Reply;
use herdr_client::AgentStatus;

async fn unmanaged(r: &Rig, pane: &str) -> herd_store::model::Session {
    let p = pane.to_string();
    r.until(
        "an unmanaged row for the agent",
        Duration::from_secs(5),
        || async {
            r.live_sessions()
                .await
                .iter()
                .any(|s| s.pane_id.as_deref() == Some(p.as_str()))
        },
    )
    .await;
    r.live_sessions()
        .await
        .into_iter()
        .find(|s| s.pane_id.as_deref() == Some(pane))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a2_herdr_agents_become_session_rows() {
    let r = Rig::ready().await;
    let pane = r.first_pane();
    assert!(r
        .fake
        .with_model(|m| m.add_agent(&pane, Some("helper"), "claude", AgentStatus::Idle)));
    let s = unmanaged(&r, &pane).await;
    assert_eq!(s.role, None, "unmanaged: role NULL");
    assert_eq!(s.harness, "claude");
    assert_eq!(s.name.as_deref(), Some("helper"));
    assert!(s.terminal_id.is_some());
    let out = r.herd(Some(&pane), None, &["--json", "whoami"]).await;
    assert_eq!(out.code, 0);
    assert_eq!(json_of(&out)["actor"]["kind"], "local");
}

async fn statuses(r: &Rig, sid: &str) -> Vec<String> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "session.status" && e.session_id.as_deref() == Some(sid))
        .map(|e| e.payload.to_value()["status"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a2_status_changes_follow_d6() {
    let r = Rig::ready().await;
    let pane = r.first_pane();
    r.fake
        .with_model(|m| m.add_agent(&pane, Some("helper"), "claude", AgentStatus::Idle));
    let s = unmanaged(&r, &pane).await;
    let sid = s.id.clone();
    let step = |st: AgentStatus, want: &'static str| {
        let r = &r;
        let sid = sid.clone();
        let pane = pane.clone();
        async move {
            r.fake.set_agent_status(&pane, st);
            r.until(want, Duration::from_secs(5), || async {
                r.session(&sid).await.status.as_str() == want
            })
            .await;
        }
    };
    let base = statuses(&r, &sid).await.len();
    step(AgentStatus::Working, "working").await;
    step(AgentStatus::Idle, "idle").await;
    let ev = r.events().await;
    assert!(
        ev.iter().any(|e| e.kind == "signal.session.turn_done"
            && e.session_id.as_deref() == Some(sid.as_str())),
        "turn_done opened"
    );
    step(AgentStatus::Done, "done").await;
    step(AgentStatus::Idle, "idle").await;
    assert_eq!(
        statuses(&r, &sid).await[base..],
        ["working", "idle"],
        "idle and done are one state"
    );
    step(AgentStatus::Working, "working").await;
    let ev = r.events().await;
    assert!(
        ev.iter()
            .any(|e| e.kind == "signal.closed"
                && e.payload.to_value()["kind"] == "session.turn_done"),
        "turn_done closed"
    );
    step(AgentStatus::Blocked, "blocked").await;
    step(AgentStatus::Idle, "idle").await;
    assert_eq!(
        statuses(&r, &sid).await[base..],
        ["working", "idle", "working", "blocked", "idle"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a2_lost_herdr_is_one_unreachable_state() {
    let mut r = Rig::ready().await;
    let pane = r.first_pane();
    r.fake
        .with_model(|m| m.add_agent(&pane, Some("helper"), "claude", AgentStatus::Idle));
    let s = unmanaged(&r, &pane).await;
    r.until("idle", Duration::from_secs(5), || async {
        r.session(&s.id).await.status.as_str() == "idle"
    })
    .await;
    r.fake.stop().await;
    r.until("unreachable", Duration::from_secs(5), || async {
        r.d().herdr() == HerdrView::Unreachable
    })
    .await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(count(&r, "herdr.lost").await, 1, "one herdr.lost");
    let out = r.herd(None, None, &["--json", "version"]).await;
    let caps = json_of(&out)["daemon"]["capabilities"].clone();
    assert!(
        !caps
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c.as_str().is_some_and(|c| c.starts_with("herdr"))),
        "{caps}"
    );
    assert_eq!(r.session(&s.id).await.status.as_str(), "unknown");
    // Back, answering ping with server_unavailable twice: attempts are spaced by the backoff.
    r.fake
        .script("ping", Reply::error("server_unavailable", "starting"));
    r.fake
        .script("ping", Reply::error("server_unavailable", "starting"));
    r.fake.clear_requests();
    r.fake.restart().await.unwrap();
    let mut seen: Vec<Instant> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while seen.len() < 3 && Instant::now() < deadline {
        let n = r.requests("ping").len();
        while seen.len() < n {
            seen.push(Instant::now());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(seen.len() >= 3, "three attempts");
    for w in seen.windows(2) {
        assert!(
            w[1] - w[0] >= Duration::from_millis(150),
            "attempts spaced by the backoff: {:?}",
            w[1] - w[0]
        );
    }
    r.until("connected again", Duration::from_secs(10), || async {
        matches!(r.d().herdr(), HerdrView::Connected { .. })
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        count(&r, "herdr.connected").await,
        2,
        "one herdr.connected per return"
    );
    assert!(
        !r.requests("session.snapshot").is_empty(),
        "snapshot read after the connect"
    );
    assert!(
        !r.kinds().await.iter().any(|k| k == "signal.session.gone"),
        "no session.gone within the grace"
    );
    let _ = r.owner().await;
}

/// The worker's incidents of one kind, open or closed, oldest first.
async fn incidents(r: &Rig, sid: &str, kind: &str) -> Vec<herd_store::model::Incident> {
    let (s, k) = (sid.to_string(), kind.to_string());
    let mut all: Vec<_> = r
        .d()
        .store()
        .read(move |v| v.incidents_of(None, Some(&s)))
        .await
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == k)
        .collect();
    all.sort_by_key(|i| i.opened_at);
    all
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a2_a_stuck_worker_is_one_signal_until_it_finishes_a_turn() {
    // The whole path: fake herdr, the real observer, herdd's store. A worker that rests
    // without a milestone gets one `session.idle_stuck`. A reconnect that leaves herdr's
    // `completion_seq` as it was and a status herdr is unsure of finish no turn, so they
    // neither close the incident nor open another, and raise no `session.turn_done`. Only a
    // finished turn ends the episode, and the next one needs the whole limit again. Before,
    // every one of these opened a new incident, and herdd filed a `nudge.continue` for each.
    let stuck = Duration::from_millis(1500);
    let mut r = Rig::prepared().await;
    r.timings.idle_stuck_override = Some(stuck);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    r.until("the stuck signal", Duration::from_secs(10), || async {
        incidents(&r, &worker, "session.idle_stuck").await.len() == 1
    })
    .await;
    let turns = incidents(&r, &worker, "session.turn_done").await.len();
    assert_eq!(turns, 1, "the first prompt's turn finished");
    let seq = r.session(&worker).await.completion_seq;
    assert!(
        seq.is_some_and(|n| n > 0),
        "herdr's number is stored: {seq:?}"
    );

    // herd loses herdr and finds it again: the same agent, the same `completion_seq`.
    r.fake.stop().await;
    r.until("unreachable", Duration::from_secs(5), || async {
        r.d().herdr() == HerdrView::Unreachable
    })
    .await;
    r.fake.restart().await.unwrap();
    r.until("resting again", Duration::from_secs(10), || async {
        r.session(&worker).await.status.is_resting()
    })
    .await;
    assert_eq!(r.session(&worker).await.completion_seq, seq);
    // herdr is unsure of the status for a moment, three times.
    for _ in 0..3 {
        for (status, want) in [
            (AgentStatus::Unknown, "unknown"),
            (AgentStatus::Idle, "idle"),
        ] {
            r.fake.set_agent_status(&wpane, status);
            r.until(want, Duration::from_secs(5), || async {
                r.session(&worker).await.status.as_str() == want
            })
            .await;
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let all = incidents(&r, &worker, "session.idle_stuck").await;
    assert_eq!(all.len(), 1, "one episode, one signal: {all:#?}");
    assert!(all[0].closed_at.is_none(), "nothing closed it");
    assert_eq!(
        incidents(&r, &worker, "session.turn_done").await.len(),
        turns,
        "no turn finished"
    );
    let nudges = r
        .d()
        .store()
        .read(|v| v.commands(&herd_store::model::CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.kind == "nudge.continue")
        .count();
    assert_eq!(nudges, 1, "one nudge for the one incident");

    // A real turn that reaches no milestone: the episode ends, and the next signal comes
    // one whole limit after the turn finished.
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    r.until("working", Duration::from_secs(5), || async {
        r.session(&worker).await.status.as_str() == "working"
    })
    .await;
    assert!(
        incidents(&r, &worker, "session.idle_stuck").await[0]
            .closed_at
            .is_none(),
        "working alone closes nothing"
    );
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    r.until(
        "the second stuck signal",
        Duration::from_secs(10),
        || async { incidents(&r, &worker, "session.idle_stuck").await.len() == 2 },
    )
    .await;
    let all = incidents(&r, &worker, "session.idle_stuck").await;
    assert!(all[0].closed_at.is_some());
    let finished = r.session(&worker).await.last_turn_done_at.unwrap();
    assert!(
        all[1].opened_at - finished >= stuck.as_millis() as i64,
        "{all:#?}"
    );
    assert_eq!(
        incidents(&r, &worker, "session.turn_done").await.len(),
        turns + 1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a2_a_restored_pane_that_loads_its_conversation_finishes_no_turn() {
    // The whole path again: fake herdr, the real observer, herdd's store. herdr restarts and
    // starts the worker's agent again in its pane. The agent shows `working` while it loads
    // its conversation and then rests, and herdr marks that rest as completed work, as it
    // does for any agent it saw working. herd must not: nothing was done. So the first rest
    // herd reads after a restored binding is taken as it is, and the turn after it counts.
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let before = r.session(&worker).await;
    let name = before.name.clone().unwrap();
    let turns = incidents(&r, &worker, "session.turn_done").await.len();
    assert_eq!(turns, 1, "the first prompt's turn finished");
    let connected = count(&r, "herdr.connected").await;
    r.fake.restart_like_herdr().await.unwrap();
    r.until("lost and back", Duration::from_secs(10), || async {
        count(&r, "herdr.connected").await > connected
    })
    .await;
    assert!(r.fake.with_model(|m| m.add_agent(
        &wpane,
        Some(&name),
        "claude",
        AgentStatus::Working
    )));
    // herd reads the restored agent while it still works: the case that went wrong.
    r.until(
        "working after the restore",
        Duration::from_secs(10),
        || async {
            let s = r.session(&worker).await;
            s.terminal_id != before.terminal_id && s.status.as_str() == "working"
        },
    )
    .await;
    assert!(r.events().await.iter().any(|e| {
        e.kind == "session.bound"
            && e.session_id.as_deref() == Some(worker.as_str())
            && e.payload.to_value()["restored"] == true
    }));
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    r.until("resting after the load", Duration::from_secs(5), || async {
        r.session(&worker).await.status.as_str() == "idle"
    })
    .await;
    let s = r.session(&worker).await;
    assert!(
        s.completion_seq.is_some_and(|n| n > 0),
        "herdr marked the rest as completed work, and herd stored its number: {:?}",
        s.completion_seq
    );
    assert_eq!(
        incidents(&r, &worker, "session.turn_done").await.len(),
        turns,
        "loading a conversation finished no turn"
    );
    assert_eq!(s.last_turn_done_at, before.last_turn_done_at);

    // The next turn is a real one and counts.
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    r.until("working", Duration::from_secs(5), || async {
        r.session(&worker).await.status.as_str() == "working"
    })
    .await;
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    r.until("the next finished turn", Duration::from_secs(5), || async {
        incidents(&r, &worker, "session.turn_done").await.len() == turns + 1
    })
    .await;
    assert!(r.session(&worker).await.last_turn_done_at > before.last_turn_done_at);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a2_a_turn_whose_number_herdr_cleared_before_herd_read_it_still_counts() {
    // A turn ends and herdr is unsure of the status for a moment right after it: working,
    // idle with a `completion_seq`, unknown, idle, faster than herd reads. herd sees a rest
    // after `working` with no number. The turn finished all the same; once herd read this as
    // nothing, so no `session.turn_done` opened and the stuck clock did not move. Whichever
    // of the three states herd happens to read, it counts the one turn once.
    let mut r = Rig::ready().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    let turns = incidents(&r, &worker, "session.turn_done").await.len();
    let before = r.session(&worker).await;
    r.fake.set_agent_status(&wpane, AgentStatus::Working);
    r.until("working", Duration::from_secs(5), || async {
        r.session(&worker).await.status.as_str() == "working"
    })
    .await;
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    r.fake.set_agent_status(&wpane, AgentStatus::Unknown);
    r.fake.set_agent_status(&wpane, AgentStatus::Idle);
    r.until("the finished turn", Duration::from_secs(5), || async {
        incidents(&r, &worker, "session.turn_done").await.len() == turns + 1
    })
    .await;
    r.until("idle", Duration::from_secs(5), || async {
        r.session(&worker).await.status.as_str() == "idle"
    })
    .await;
    assert!(r.session(&worker).await.last_turn_done_at > before.last_turn_done_at);
    // The same rest read again is no second turn.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        incidents(&r, &worker, "session.turn_done").await.len(),
        turns + 1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a2_a_herdr_without_completion_seq_still_shows_finished_turns() {
    // A herdr from before 0.9.2 reports no `completion_seq`. herd reads it as it did
    // before: resting after `working` is a finished turn.
    let r = Rig::ready().await;
    r.fake.with_model(|m| m.omit_completion_seq());
    let pane = r.first_pane();
    r.fake
        .with_model(|m| m.add_agent(&pane, Some("helper"), "claude", AgentStatus::Idle));
    let s = unmanaged(&r, &pane).await;
    for round in 1..=2 {
        for (status, want) in [
            (AgentStatus::Working, "working"),
            (AgentStatus::Done, "done"),
        ] {
            r.fake.set_agent_status(&pane, status);
            r.until(want, Duration::from_secs(5), || async {
                r.session(&s.id).await.status.as_str() == want
            })
            .await;
        }
        assert_eq!(incidents(&r, &s.id, "session.turn_done").await.len(), round);
    }
    assert_eq!(r.session(&s.id).await.completion_seq, Some(0));
}

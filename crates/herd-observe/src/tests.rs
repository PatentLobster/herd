//! Unit tests of one reconcile pass (data.md section 5) against a real store
//! with a manual clock and synthetic `agent.list` rows. No herdr is involved.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use herd_protocol::{CommandKind, IncidentKind, ItemState, Role, SessionState, SessionStatus};
use herd_store::inject::ManualClock;
use herd_store::model::{
    Decided, EventDraft, IncidentSource, NewCommand, NewItem, NewPlan, NewSession, Origin, Session,
    Subject,
};
use herd_store::{OpenOptions, Store};
use herdr_client::{AgentInfo, AgentSessionInfo, AgentSessionRefKind, AgentStatus};

use super::{reconcile, Pass, PassOut};

const T0: i64 = 1_800_000_000_000;

struct Fx {
    store: Store,
    clock: Arc<ManualClock>,
    _dir: tempfile::TempDir,
}

fn fx() -> Fx {
    let dir = herd_testkit::test_dir();
    let clock = Arc::new(ManualClock::new(T0));
    let (store, _) = Store::open(
        OpenOptions::new(dir.path().join("herd.db"), "7f3a9c21", "example").clock(clock.clone()),
    )
    .expect("store");
    store
        .write(Origin::herdd(), |tx| {
            tx.create_plan(
                NewPlan::new("demo", "Demo"),
                EventDraft::new(herd_protocol::EventKind::PlanRegistered),
            )?;
            tx.create_item(NewItem::new("demo", "a", herd_protocol::DoneRule::Manual))
                .map(drop)
        })
        .wait()
        .unwrap();
    Fx {
        store,
        clock,
        _dir: dir,
    }
}

fn agent(terminal: &str, pane: &str, name: Option<&str>, status: AgentStatus) -> AgentInfo {
    AgentInfo {
        terminal_id: terminal.into(),
        name: name.map(str::to_string),
        agent: Some("claude".into()),
        agent_status: status,
        workspace_id: "w1".into(),
        tab_id: "w1:t1".into(),
        pane_id: pane.into(),
        ..AgentInfo::default()
    }
}

fn pass(agents: Vec<AgentInfo>, lifetime_started_at: i64) -> Pass {
    let mut kinds = BTreeMap::new();
    kinds.insert("claude".to_string(), "claude".to_string());
    // As `apply` does: every terminal this pass lists is one herdr listed since connecting.
    let listed = Arc::new(agents.iter().map(|a| a.terminal_id.clone()).collect());
    Pass {
        agents,
        skipped: 0,
        dead_panes: Vec::new(),
        lifetime_started_at,
        listed,
        in_grace: false,
        hints: Vec::new(),
        harness_of_kind: kinds,
        start_window_ms: 5_000,
        gone_after: 2,
        idle_stuck_ms: i64::MAX,
        misses: HashMap::new(),
        notice_skipped: false,
        before: HashMap::new(),
    }
}

fn run(f: &Fx, p: Pass) -> PassOut {
    f.store
        .write(Origin::herdd(), move |tx| reconcile(tx, p))
        .wait()
        .expect("reconcile")
}

fn worker(f: &Fx, name: &str) -> String {
    let mut s = NewSession::new("claude", Some(Role::Worker));
    s.name = Some(name.into());
    s.plan_id = Some("demo".into());
    s.item_id = Some("demo/a".into());
    f.store
        .write(Origin::herdd(), move |tx| tx.create_session(s))
        .wait()
        .unwrap()
        .id
}

fn bind(f: &Fx, sid: &str, terminal: &str, pane: &str) {
    let (s, t, p) = (sid.to_string(), terminal.to_string(), pane.to_string());
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.bind_session(&s, &t, &p, false)
        })
        .wait()
        .unwrap();
}

fn session(f: &Fx, sid: &str) -> Session {
    let s = sid.to_string();
    f.store
        .read(move |v| v.session(&s))
        .wait()
        .unwrap()
        .expect("session")
}

fn sessions(f: &Fx) -> Vec<Session> {
    f.store
        .read(|v| v.sessions(&herd_store::model::SessionFilter::default()))
        .wait()
        .unwrap()
}

fn open_incidents(f: &Fx, sid: &str, kind: IncidentKind) -> Vec<herd_store::model::Incident> {
    let s = sid.to_string();
    f.store
        .read(move |v| v.incidents_of(None, Some(&s)))
        .wait()
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == kind.as_str() && i.closed_at.is_none())
        .collect()
}

fn item_state(f: &Fx) -> ItemState {
    f.store
        .read(|v| v.item("demo/a"))
        .wait()
        .unwrap()
        .unwrap()
        .state
}

/// The pane herd created for a start, recorded before `agent.start` (now on the clock),
/// with the terminal `t1` herdr gave it.
fn place(f: &Fx, sid: &str, pane: &str) {
    place_in(f, sid, pane, "t1");
}

fn place_in(f: &Fx, sid: &str, pane: &str, terminal: &str) {
    let (s, p, t) = (sid.to_string(), pane.to_string(), terminal.to_string());
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.place_session(&s, &p, &t, "test").map(drop)
        })
        .wait()
        .unwrap();
}

fn notices(f: &Fx) -> Vec<String> {
    f.store
        .read(|v| {
            v.events(&herd_store::model::EventQuery::since(
                herd_protocol::Since::Zero,
            ))
        })
        .wait()
        .unwrap()
        .events
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.as_str().to_string())
        .collect()
}

#[test]
fn order_3_completes_a_start_and_runs_the_workers_item() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    place(&f, &sid, "w1:p1");
    f.clock.advance(500);
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
            T0,
        ),
    );
    let s = session(&f, &sid);
    assert_eq!(s.state, SessionState::Live);
    assert_eq!(s.terminal_id.as_deref(), Some("t1"));
    // data.md section 4: a worker that became live runs its item.
    assert_eq!(item_state(&f), ItemState::Running);
}

#[test]
fn order_3_only_inside_the_start_window() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    place(&f, &sid, "w1:p1");
    f.clock.advance(6_000);
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
            T0,
        ),
    );
    // Not matched: the starting row is ended lost, and the agent is an unmanaged row.
    let s = session(&f, &sid);
    assert_eq!(s.state, SessionState::Lost);
    assert_eq!(open_incidents(&f, &sid, IncidentKind::SessionGone).len(), 1);
    let unmanaged: Vec<_> = sessions(&f)
        .into_iter()
        .filter(|s| s.role.is_none())
        .collect();
    assert_eq!(unmanaged.len(), 1);
    assert_eq!(item_state(&f), ItemState::Todo);
}

#[test]
fn order_3_never_binds_by_name_alone() {
    // A start that got no answer: the owner runs an agent with the row's name in a pane of
    // their own. It is not the agent herd started, so it is never bound to the row.
    let f = fx();
    let sid = worker(&f, "demo-a");
    place(&f, &sid, "w1:p1");
    f.clock.advance(500);
    run(
        &f,
        pass(
            vec![agent("t7", "w9:p1", Some("demo-a"), AgentStatus::Idle)],
            T0,
        ),
    );
    let s = session(&f, &sid);
    assert_eq!(s.state, SessionState::Starting);
    assert!(s.terminal_id.is_none());
    assert_eq!(s.pane_id.as_deref(), Some("w1:p1"));
    let owners: Vec<_> = sessions(&f)
        .into_iter()
        .filter(|x| x.terminal_id.as_deref() == Some("t7"))
        .collect();
    assert_eq!(owners.len(), 1);
    assert!(owners[0].role.is_none(), "the owner's agent is unmanaged");
    // A row whose start never recorded a pane is never bound by order 3 either.
    let f = fx();
    let sid = worker(&f, "demo-a");
    f.clock.advance(500);
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
            T0,
        ),
    );
    assert_eq!(session(&f, &sid).state, SessionState::Starting);
    // Nor an agent of another harness in the right pane with the right name.
    let f = fx();
    let sid = worker(&f, "demo-a");
    place(&f, &sid, "w1:p1");
    f.clock.advance(500);
    let mut other = agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle);
    other.agent = Some("codex".into());
    run(&f, pass(vec![other], T0));
    assert_eq!(session(&f, &sid).state, SessionState::Starting);
}

#[test]
fn order_3_never_binds_another_agent_in_herds_pane() {
    // A start that got no answer: the owner starts an agent of their own in the pane herd
    // created (it holds that pane's terminal) without herd's name. It is not the agent herd
    // started: never bound to the row, an unmanaged row of its own.
    let f = fx();
    let sid = worker(&f, "demo-a");
    place(&f, &sid, "w1:p1");
    f.clock.advance(500);
    run(
        &f,
        pass(vec![agent("t1", "w1:p1", None, AgentStatus::Idle)], T0),
    );
    let s = session(&f, &sid);
    assert_eq!(s.state, SessionState::Starting);
    assert!(s.terminal_id.is_none());
    let rows: Vec<_> = sessions(&f)
        .into_iter()
        .filter(|x| x.terminal_id.as_deref() == Some("t1"))
        .collect();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].role.is_none(), "the owner's agent is unmanaged");
    // herd's pane id given to a new pane of the owner's (another terminal), where an agent
    // with herd's name runs: not herd's pane any more.
    let f = fx();
    let sid = worker(&f, "demo-a");
    place_in(&f, &sid, "w1:p1", "t1");
    f.clock.advance(500);
    run(
        &f,
        pass(
            vec![agent("t2", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
            T0,
        ),
    );
    assert_eq!(session(&f, &sid).state, SessionState::Starting);
}

#[test]
fn order_3_takes_only_a_starting_row_and_only_its_own_placement() {
    use super::order_three;
    let a = agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle);
    let row = |state: SessionState| Session {
        id: "s_x".into(),
        harness: "claude".into(),
        harness_session_id: None,
        harness_session_path: None,
        role: Some("worker".into()),
        name: Some("demo-a".into()),
        plan_id: None,
        item_id: None,
        cwd: None,
        worktree: None,
        perm: None,
        model: None,
        state,
        status: SessionStatus::Unknown,
        blocked_kind: None,
        blocked_text: None,
        status_at: None,
        last_milestone_at: None,
        terminal_id: None,
        pane_id: Some("w1:p1".into()),
        bound_at: Some(T0 + 10),
        contract_via: None,
        composer_dirty: false,
        created_at: T0,
        ended_at: None,
        harness_version: None,
        completion_seq: None,
        last_turn_done_at: None,
    };
    let ok = |s: &Session, a: &AgentInfo, placed: Option<&str>| {
        order_three(s, a, "claude", placed, T0, T0 - 1)
    };
    assert!(ok(&row(SessionState::Starting), &a, Some("t1")));
    // A lost row whose pane, name and terminal match is a restore, never herd's own.
    assert!(!ok(&row(SessionState::Lost), &a, Some("t1")));
    assert!(!ok(&row(SessionState::Live), &a, Some("t1")));
    // No placement, or another terminal in the pane.
    assert!(!ok(&row(SessionState::Starting), &a, None));
    assert!(!ok(&row(SessionState::Starting), &a, Some("t2")));
    // An agent without herd's name, or with another one.
    let mut unnamed = a.clone();
    unnamed.name = None;
    assert!(!ok(&row(SessionState::Starting), &unnamed, Some("t1")));
    let mut other = a.clone();
    other.name = Some("mine".into());
    assert!(!ok(&row(SessionState::Starting), &other, Some("t1")));
    // A row without a name never matches an unnamed agent.
    let mut nameless = row(SessionState::Starting);
    nameless.name = None;
    assert!(!ok(&nameless, &unnamed, Some("t1")));
    // Another pane, another harness, an earlier lifetime, outside the window.
    let mut elsewhere = a.clone();
    elsewhere.pane_id = "w9:p1".into();
    assert!(!ok(&row(SessionState::Starting), &elsewhere, Some("t1")));
    assert!(!order_three(
        &row(SessionState::Starting),
        &a,
        "codex",
        Some("t1"),
        T0,
        T0 - 1
    ));
    assert!(!order_three(
        &row(SessionState::Starting),
        &a,
        "claude",
        Some("t1"),
        T0 + 11,
        T0 - 1
    ));
    assert!(!order_three(
        &row(SessionState::Starting),
        &a,
        "claude",
        Some("t1"),
        T0,
        T0 + 1
    ));
}

#[test]
fn order_3_needs_the_pane_of_this_herdr_lifetime() {
    // The pane was created before the latest herdr.connected: herdr reuses pane ids after
    // a restart, so the agent in that pane id now may be the owner's.
    let f = fx();
    let sid = worker(&f, "demo-a");
    place(&f, &sid, "w1:p1");
    f.clock.advance(500);
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
            T0 + 100,
        ),
    );
    let s = session(&f, &sid);
    assert_eq!(s.state, SessionState::Starting);
    assert!(s.terminal_id.is_none());
}

#[test]
fn another_agent_in_the_terminal_of_a_row_herd_started_ends_the_row() {
    // herd's agent exits and another agent starts in herd's pane before a poll sees the
    // pane empty: herdr keeps the pane's terminal, so only the name tells them apart.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    f.clock.advance(100);
    run(
        &f,
        pass(vec![agent("t1", "w1:p1", None, AgentStatus::Idle)], T0),
    );
    let s = session(&f, &sid);
    assert_eq!(s.state, SessionState::Lost);
    assert!(s.terminal_id.is_none());
    assert_eq!(open_incidents(&f, &sid, IncidentKind::SessionGone).len(), 1);
    assert!(notices(&f).iter().any(|n| n.contains("another agent")));
    // The new agent is an unmanaged row of its own, and the old row is not bound again.
    let rows: Vec<_> = sessions(&f)
        .into_iter()
        .filter(|x| x.terminal_id.as_deref() == Some("t1"))
        .collect();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].role.is_none());
    f.clock.advance(100);
    run(
        &f,
        pass(vec![agent("t1", "w1:p1", None, AgentStatus::Idle)], T0),
    );
    assert_eq!(session(&f, &sid).state, SessionState::Lost);
    // The same with herd's name but another kind of agent.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    let mut other = agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle);
    other.agent = Some("codex".into());
    run(&f, pass(vec![other], T0));
    assert_eq!(session(&f, &sid).state, SessionState::Lost);
}

#[test]
fn an_unmanaged_row_follows_whatever_agent_holds_its_terminal() {
    // Rows herd did not start are never acted on: a new agent in their terminal changes
    // nothing.
    let f = fx();
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("mine"), AgentStatus::Idle)],
            T0,
        ),
    );
    let before = sessions(&f);
    assert_eq!(before.len(), 1);
    f.clock.advance(100);
    run(
        &f,
        pass(vec![agent("t1", "w1:p1", None, AgentStatus::Idle)], T0),
    );
    let after = sessions(&f);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].state, SessionState::Live);
}

#[test]
fn order_2_follows_the_terminal_within_one_lifetime() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    f.clock.advance(100);
    // The same terminal in another pane (a moved pane): re-bound, not restored.
    run(
        &f,
        pass(vec![agent("t1", "w1:p9", None, AgentStatus::Idle)], T0),
    );
    let s = session(&f, &sid);
    assert_eq!(s.pane_id.as_deref(), Some("w1:p9"));
    // After a herdd restart (the connection began after the binding) herdr lists the same
    // terminal: herdr never gives a terminal id out twice, so it is the same terminal in the
    // same herdr, and order 2 still follows it.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    f.clock.advance(100);
    run(
        &f,
        pass(vec![agent("t1", "w1:p9", None, AgentStatus::Idle)], T0 + 50),
    );
    assert_eq!(session(&f, &sid).pane_id.as_deref(), Some("w1:p9"));
}

fn bound_events(f: &Fx) -> usize {
    f.store
        .read(|v| {
            v.events(&herd_store::model::EventQuery::since(
                herd_protocol::Since::Zero,
            ))
        })
        .wait()
        .unwrap()
        .events
        .into_iter()
        .filter(|e| e.kind == "session.bound")
        .count()
}

#[test]
fn a_herdd_restart_keeps_the_binding_of_a_terminal_herdr_lists_again() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    let before = session(&f, &sid);
    let bound = bound_events(&f);
    // herdd restarted: the connection began after the binding, and herdr lists the row's
    // terminal in its pane. The binding stays as it is: not made again, not restored.
    f.clock.advance(1_000);
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
            T0 + 500,
        ),
    );
    let s = session(&f, &sid);
    assert_eq!(s.state, SessionState::Live);
    assert_eq!(
        (s.terminal_id.as_deref(), s.pane_id.as_deref(), s.bound_at),
        (Some("t1"), Some("w1:p1"), before.bound_at)
    );
    assert_eq!(bound_events(&f), bound, "no new binding");
    // The agent shuts down after `/exit`: herdr lists it with herd's name and no kind. In the
    // row's terminal of this herdr, that is herd's agent leaving, not another agent.
    f.clock.advance(100);
    run(
        &f,
        pass(
            vec![no_kind(agent(
                "t1",
                "w1:p1",
                Some("demo-a"),
                AgentStatus::Idle,
            ))],
            T0 + 500,
        ),
    );
    assert_eq!(session(&f, &sid).state, SessionState::Live);
    assert!(!notices(&f).iter().any(|n| n.contains("another agent")));
    // Another name in that terminal is another agent, after a herdd restart too.
    f.clock.advance(100);
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("mine"), AgentStatus::Idle)],
            T0 + 500,
        ),
    );
    assert_eq!(session(&f, &sid).state, SessionState::Lost);
}

#[test]
fn order_2c_rebinds_by_pane_after_a_restart_and_says_restored() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    f.clock.advance(1_000);
    // A new lifetime: new terminal ids; the agent of the same harness in the stored pane.
    run(
        &f,
        pass(
            vec![agent("t9", "w1:p1", None, AgentStatus::Idle)],
            T0 + 500,
        ),
    );
    let s = session(&f, &sid);
    assert_eq!(s.terminal_id.as_deref(), Some("t9"));
    assert!(s.perm.is_none(), "restored without herd's flags");
    let restored = f
        .store
        .read(|v| {
            v.events(&herd_store::model::EventQuery::since(
                herd_protocol::Since::Zero,
            ))
        })
        .wait()
        .unwrap()
        .events
        .into_iter()
        .any(|e| e.kind == "session.bound" && e.payload.to_value()["restored"] == true);
    assert!(restored);
}

#[test]
fn order_2b_binds_an_unbound_row_named_from_its_pane() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    let s2 = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.end_session(&s2, herd_store::model::SessionEnd::Lost, "test")
        })
        .wait()
        .unwrap();
    f.clock.advance(1_000);
    let mut p = pass(
        vec![agent("t5", "w2:p3", None, AgentStatus::Idle)],
        T0 + 500,
    );
    p.hints = vec![(sid.clone(), "w2:p3".to_string())];
    let out = run(&f, p);
    let s = session(&f, &sid);
    assert_eq!(s.state, SessionState::Live);
    assert_eq!(s.pane_id.as_deref(), Some("w2:p3"));
    assert!(out.unused_hints.is_empty());
}

#[test]
fn order_1_never_takes_a_row_that_order_2_still_matches() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    let s2 = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.report_harness_session(&s2, "hs-1", Some("startup"))
                .map(drop)
        })
        .wait()
        .unwrap();
    f.clock.advance(100);
    // A nested run of the same harness reports the row's id from another pane, and it is
    // listed first; the row's own terminal is listed second.
    let mut nested = agent("t2", "w1:p2", None, AgentStatus::Idle);
    nested.agent_session = Some(AgentSessionInfo {
        source: "hook".into(),
        agent: "claude".into(),
        kind: AgentSessionRefKind::Id,
        value: "hs-1".into(),
    });
    run(
        &f,
        pass(
            vec![
                nested,
                agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle),
            ],
            T0,
        ),
    );
    let s = session(&f, &sid);
    assert_eq!(
        s.terminal_id.as_deref(),
        Some("t1"),
        "order 2 keeps the row"
    );
    assert_eq!(s.pane_id.as_deref(), Some("w1:p1"));
}

#[test]
fn absence_counts_after_exactly_gone_after_complete_polls() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    // Within the grace, and on incomplete answers: never counted.
    let mut p = pass(Vec::new(), T0);
    p.in_grace = true;
    let out = run(&f, p);
    assert!(out.misses.is_empty());
    let mut p = pass(Vec::new(), T0);
    p.skipped = 1;
    let out = run(&f, p);
    assert!(out.misses.is_empty());
    assert_eq!(session(&f, &sid).state, SessionState::Live);
    // One complete miss: still live.
    let out = run(&f, pass(Vec::new(), T0));
    assert_eq!(out.misses.get(&sid), Some(&1));
    assert_eq!(session(&f, &sid).state, SessionState::Live);
    assert!(open_incidents(&f, &sid, IncidentKind::SessionGone).is_empty());
    // The second: lost, the pane kept, session.gone opened.
    let mut p = pass(Vec::new(), T0);
    p.misses = out.misses;
    let out = run(&f, p);
    let s = session(&f, &sid);
    assert_eq!(s.state, SessionState::Lost);
    assert_eq!(s.pane_id.as_deref(), Some("w1:p1"), "lost keeps the pane");
    assert_eq!(open_incidents(&f, &sid, IncidentKind::SessionGone).len(), 1);
    assert!(out.misses.is_empty());
    // A row seen again resets its count.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    let out = run(&f, pass(Vec::new(), T0));
    let mut p = pass(
        vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
        T0,
    );
    p.misses = out.misses;
    let out = run(&f, p);
    assert!(out.misses.is_empty());
}

#[test]
fn a_start_in_flight_belongs_to_the_executor() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    let s2 = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.submit_command(
                NewCommand::new(
                    "c_01JSTARTINFLIGHT00000001",
                    CommandKind::SessionStart,
                    Decided::Approved,
                )
                .subject(Subject {
                    plan: Some("demo".into()),
                    item: Some("demo/a".into()),
                    session: Some(s2),
                })
                .expires_at(T0 + 600_000),
            )
            .map(drop)
        })
        .wait()
        .unwrap();
    f.clock.advance(60_000);
    let before = sessions(&f).len();
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
            T0,
        ),
    );
    // Not bound by order 3, not ended past the window, no unmanaged duplicate.
    let s = session(&f, &sid);
    assert_eq!(s.state, SessionState::Starting);
    assert!(s.terminal_id.is_none());
    assert_eq!(sessions(&f).len(), before);
    assert!(open_incidents(&f, &sid, IncidentKind::SessionGone).is_empty());
}

#[test]
fn a_running_close_belongs_to_the_executor() {
    // After a clean `/exit` the agent leaves herdr's list before the executor has
    // closed the pane and ended the row; the observer must not end it `lost` meanwhile.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    let s2 = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.submit_command(
                NewCommand::new(
                    "c_01JCLOSERUNNING000000001",
                    CommandKind::SessionClose,
                    Decided::Approved,
                )
                .subject(Subject::session(s2))
                .expires_at(T0 + 600_000),
            )
            .map(drop)
        })
        .wait()
        .unwrap();
    // Approved (perhaps held for minutes): absence still counts.
    let out = run(&f, pass(Vec::new(), T0));
    assert_eq!(out.misses.get(&sid), Some(&1));
    // Running: never counted, however many passes miss it.
    // The handle stays alive: dropping a `Running` ends the command.
    let _running = match f
        .store
        .record_intent("c_01JCLOSERUNNING000000001", |_, _| {
            Ok(herd_store::IntentCheck::Go)
        })
        .wait()
        .unwrap()
    {
        herd_store::Intent::Started(run) => run,
        other => panic!("intent: {other:?}"),
    };
    let mut misses = out.misses;
    for _ in 0..3 {
        let mut p = pass(Vec::new(), T0);
        p.misses = misses;
        misses = run(&f, p).misses;
    }
    assert!(misses.is_empty());
    assert_eq!(session(&f, &sid).state, SessionState::Live);
    assert!(open_incidents(&f, &sid, IncidentKind::SessionGone).is_empty());
}

#[test]
fn the_exit_line_of_a_running_close_is_no_finished_turn() {
    // Live smoke, second run: herdr reports `working` then `done` while Claude handles
    // `/exit`. While the close runs, that is the exit, not a turn that finished.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    let s2 = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.submit_command(
                NewCommand::new(
                    "c_01JCLOSEEXITLINE00000001",
                    CommandKind::SessionClose,
                    Decided::Approved,
                )
                .subject(Subject::session(s2))
                .expires_at(T0 + 600_000),
            )
            .map(drop)
        })
        .wait()
        .unwrap();
    let _running = match f
        .store
        .record_intent("c_01JCLOSEEXITLINE00000001", |_, _| {
            Ok(herd_store::IntentCheck::Go)
        })
        .wait()
        .unwrap()
    {
        herd_store::Intent::Started(run) => run,
        other => panic!("intent: {other:?}"),
    };
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Working)],
            T0,
        ),
    );
    f.clock.advance(100);
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Done)],
            T0,
        ),
    );
    assert_eq!(
        session(&f, &sid).status,
        SessionStatus::Done,
        "the status is still written"
    );
    assert!(open_incidents(&f, &sid, IncidentKind::SessionTurnDone).is_empty());
}

#[test]
fn a_herdr_blocked_incident_opens_and_closes() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Blocked)],
            T0,
        ),
    );
    let open = open_incidents(&f, &sid, IncidentKind::SessionBlocked);
    assert_eq!(open.len(), 1);
    assert!(open[0].source_is(IncidentSource::Herdr));
    assert_eq!(session(&f, &sid).status, SessionStatus::Blocked);
    f.clock.advance(100);
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
            T0,
        ),
    );
    assert!(open_incidents(&f, &sid, IncidentKind::SessionBlocked).is_empty());
    assert_eq!(session(&f, &sid).status, SessionStatus::Idle);
}

#[test]
fn a_report_blocked_holds_until_herdr_says_working() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    let s2 = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.set_session_status(
                &s2,
                SessionStatus::Blocked,
                Some(herd_protocol::BlockedKind::Permission),
                None,
            )?;
            tx.open_incident(
                IncidentKind::SessionBlocked,
                &format!("session:{s2}"),
                "1",
                Subject::session(&s2),
                IncidentSource::Report,
            )
            .map(drop)
        })
        .wait()
        .unwrap();
    // herdr shows idle (it cannot see the hook's permission request): still blocked.
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
            T0,
        ),
    );
    assert_eq!(session(&f, &sid).status, SessionStatus::Blocked);
    assert_eq!(
        open_incidents(&f, &sid, IncidentKind::SessionBlocked).len(),
        1
    );
    // Working: the incident closes.
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Working)],
            T0,
        ),
    );
    assert_eq!(session(&f, &sid).status, SessionStatus::Working);
    assert!(open_incidents(&f, &sid, IncidentKind::SessionBlocked).is_empty());
}

#[test]
fn an_answer_older_than_the_rows_status_leaves_the_row_alone() {
    // The executor bound its agent at rest and herd asked herdr; the agent then started the
    // turn the executor typed, and the executor wrote `working` before the pass applied
    // herdr's answer, which still says idle.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    let s2 = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.set_session_status(&s2, SessionStatus::Idle, None, None)
        })
        .wait()
        .unwrap();
    let asked = session(&f, &sid);
    f.clock.advance(50);
    let s2 = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.set_session_status(&s2, SessionStatus::Working, None, None)
        })
        .wait()
        .unwrap();
    let mut p = pass(
        vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
        T0,
    );
    p.before
        .insert(sid.clone(), (asked.status, asked.status_at));
    run(&f, p);
    let s = session(&f, &sid);
    assert_eq!(s.status, SessionStatus::Working, "the turn goes on");
    assert!(open_incidents(&f, &sid, IncidentKind::SessionTurnDone).is_empty());
    // The next answer, asked after the change, is taken.
    f.clock.advance(50);
    let mut p = pass(
        vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
        T0,
    );
    p.before.insert(sid.clone(), (s.status, s.status_at));
    run(&f, p);
    assert_eq!(session(&f, &sid).status, SessionStatus::Idle);
    assert_eq!(
        open_incidents(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1
    );
}

#[test]
fn a_turn_end_opens_turn_done_and_the_next_turn_closes_it() {
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Working)],
            T0,
        ),
    );
    f.clock.advance(100);
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Done)],
            T0,
        ),
    );
    assert_eq!(
        open_incidents(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1
    );
    f.clock.advance(100);
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Working)],
            T0,
        ),
    );
    assert!(open_incidents(&f, &sid, IncidentKind::SessionTurnDone).is_empty());
}

/// herdr lists Codex 0.154.0 with its name and `agent: null` while it starts and while it
/// shuts down. The same agent with no kind.
fn no_kind(mut a: AgentInfo) -> AgentInfo {
    a.agent = None;
    a
}

#[test]
fn herds_agent_with_no_kind_in_its_own_pane_and_terminal_keeps_the_row() {
    // The row's agent shuts down: herdr drops the kind, then the row leaves. While it is
    // listed with herd's exact name, in the row's pane and terminal, in this herdr lifetime,
    // it is the row's agent: no `replaced`, no `lost`.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    for _ in 0..3 {
        f.clock.advance(100);
        run(
            &f,
            pass(
                vec![no_kind(agent(
                    "t1",
                    "w1:p1",
                    Some("demo-a"),
                    AgentStatus::Idle,
                ))],
                T0,
            ),
        );
        let s = session(&f, &sid);
        assert_eq!(s.state, SessionState::Live, "{s:?}");
        assert_eq!(s.terminal_id.as_deref(), Some("t1"));
    }
    assert!(notices(&f).is_empty(), "{:?}", notices(&f));
    assert!(open_incidents(&f, &sid, IncidentKind::SessionGone).is_empty());
    assert_eq!(
        sessions(&f).len(),
        1,
        "no unmanaged row for herd's own agent"
    );
    // The kind shows again as the row's harness: still the row's agent.
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
            T0,
        ),
    );
    assert_eq!(session(&f, &sid).state, SessionState::Live);
}

#[test]
fn an_agent_with_no_kind_is_foreign_outside_herds_name_pane_terminal_and_lifetime() {
    // Another name in the row's terminal, no kind: another agent, the row ends lost.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    f.clock.advance(100);
    run(
        &f,
        pass(
            vec![no_kind(agent(
                "t1",
                "w1:p1",
                Some("mine"),
                AgentStatus::Idle,
            ))],
            T0,
        ),
    );
    assert_eq!(session(&f, &sid).state, SessionState::Lost);
    assert!(notices(&f).iter().any(|n| n.contains("another agent")));
    // No name at all, no kind: the same.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    run(
        &f,
        pass(
            vec![no_kind(agent("t1", "w1:p1", None, AgentStatus::Idle))],
            T0,
        ),
    );
    assert_eq!(session(&f, &sid).state, SessionState::Lost);
    // herd's name and no kind in a foreign pane and another terminal: never the row's agent.
    // The row is not bound to it, and it gets an unmanaged row.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    for _ in 0..2 {
        f.clock.advance(100);
        run(
            &f,
            pass(
                vec![no_kind(agent(
                    "t9",
                    "w2:p1",
                    Some("demo-a"),
                    AgentStatus::Idle,
                ))],
                T0,
            ),
        );
    }
    let s = session(&f, &sid);
    assert_eq!(s.terminal_id.as_deref(), Some("t1"), "{s:?}");
    assert_eq!(s.pane_id.as_deref(), Some("w1:p1"), "{s:?}");
    let foreign: Vec<_> = sessions(&f)
        .into_iter()
        .filter(|x| x.terminal_id.as_deref() == Some("t9"))
        .collect();
    assert_eq!(foreign.len(), 1);
    assert!(foreign[0].role.is_none(), "{:?}", foreign[0]);
    // herd's name, the row's pane, another terminal (the pane id reused): not the row's.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    for _ in 0..2 {
        f.clock.advance(100);
        run(
            &f,
            pass(
                vec![no_kind(agent(
                    "t2",
                    "w1:p1",
                    Some("demo-a"),
                    AgentStatus::Idle,
                ))],
                T0,
            ),
        );
    }
    assert_eq!(session(&f, &sid).terminal_id.as_deref(), Some("t1"));
    assert!(sessions(&f)
        .iter()
        .any(|x| x.terminal_id.as_deref() == Some("t2") && x.role.is_none()));
    // A kind that shows up must be the row's harness: herd's name, then no kind, then codex
    // in a claude row's terminal ends the row.
    let f = fx();
    let sid = worker(&f, "demo-a");
    bind(&f, &sid, "t1", "w1:p1");
    f.clock.advance(100);
    run(
        &f,
        pass(
            vec![no_kind(agent(
                "t1",
                "w1:p1",
                Some("demo-a"),
                AgentStatus::Idle,
            ))],
            T0,
        ),
    );
    assert_eq!(session(&f, &sid).state, SessionState::Live);
    let mut other = agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle);
    other.agent = Some("codex".into());
    f.clock.advance(100);
    run(&f, pass(vec![other], T0));
    assert_eq!(session(&f, &sid).state, SessionState::Lost);
}

#[test]
fn order_3_waits_for_the_kind_and_binds_only_the_rows_harness() {
    // A start that got no answer: herd's agent in herd's pane and terminal with no kind yet is
    // neither bound nor taken for a new agent; once the kind shows it is bound.
    let f = fx();
    let sid = worker(&f, "demo-a");
    place(&f, &sid, "w1:p1");
    f.clock.advance(500);
    let kindless = no_kind(agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle));
    run(&f, pass(vec![kindless.clone()], T0));
    assert_eq!(session(&f, &sid).state, SessionState::Starting);
    assert_eq!(
        sessions(&f).len(),
        1,
        "no unmanaged row for herd's starting agent"
    );
    f.clock.advance(100);
    run(
        &f,
        pass(
            vec![agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle)],
            T0,
        ),
    );
    let s = session(&f, &sid);
    assert_eq!(s.state, SessionState::Live);
    assert_eq!(s.terminal_id.as_deref(), Some("t1"));
    // The kind that shows is another harness: never bound; the agent is unmanaged.
    let f = fx();
    let sid = worker(&f, "demo-a");
    place(&f, &sid, "w1:p1");
    f.clock.advance(500);
    run(&f, pass(vec![kindless.clone()], T0));
    let mut other = agent("t1", "w1:p1", Some("demo-a"), AgentStatus::Idle);
    other.agent = Some("codex".into());
    f.clock.advance(100);
    run(&f, pass(vec![other], T0));
    assert_ne!(session(&f, &sid).state, SessionState::Live);
    assert!(sessions(&f)
        .iter()
        .any(|x| x.terminal_id.as_deref() == Some("t1") && x.role.is_none()));
    // Another terminal than the placement, or another name: a new, unmanaged agent at once.
    for a in [
        no_kind(agent("t2", "w1:p1", Some("demo-a"), AgentStatus::Idle)),
        no_kind(agent("t1", "w1:p1", Some("mine"), AgentStatus::Idle)),
    ] {
        let f = fx();
        let sid = worker(&f, "demo-a");
        place(&f, &sid, "w1:p1");
        f.clock.advance(500);
        let t = a.terminal_id.clone();
        run(&f, pass(vec![a], T0));
        assert_eq!(session(&f, &sid).state, SessionState::Starting);
        assert!(sessions(&f)
            .iter()
            .any(|x| x.terminal_id.as_deref() == Some(t.as_str()) && x.role.is_none()));
    }
}

// ----------------------------------------------------------- herd's own signals

fn signals_at(f: &Fx, idle_ms: i64) {
    use herd_store::inject::Clock;
    let now = f.clock.now_ms();
    f.store
        .write(Origin::herdd(), move |tx| super::signals(tx, now, idle_ms))
        .wait()
        .unwrap();
}

fn resting_worker(f: &Fx) -> String {
    let sid = worker(f, "demo-a");
    bind(f, &sid, "t1", "w1:p1");
    let s = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.start_item_run(&s, None)?;
            tx.set_session_status(&s, SessionStatus::Idle, None, None)
                .map(drop)
        })
        .wait()
        .unwrap();
    sid
}

#[test]
fn idle_stuck_opens_for_a_resting_worker_without_a_milestone_and_closes_on_a_finished_turn() {
    let f = fx();
    let sid = resting_worker(&f);
    // Not long enough yet.
    signals_at(&f, 60_000);
    assert!(open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).is_empty());
    f.clock.advance(61_000);
    signals_at(&f, 60_000);
    assert_eq!(
        open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).len(),
        1
    );
    // idle to done and back is no change: still the one incident.
    let s = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.set_session_status(&s, SessionStatus::Done, None, None)?;
            tx.set_session_status(&s, SessionStatus::Idle, None, None)
                .map(drop)
        })
        .wait()
        .unwrap();
    signals_at(&f, 60_000);
    let all: Vec<_> = f
        .store
        .read({
            let s = sid.clone();
            move |v| v.incidents_of(None, Some(&s))
        })
        .wait()
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == IncidentKind::SessionIdleStuck.as_str())
        .collect();
    assert_eq!(all.len(), 1, "{all:?}");
    // The status leaves resting: that alone is no progress, the incident stays.
    let s = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.set_session_status(&s, SessionStatus::Working, None, None)
                .map(drop)
        })
        .wait()
        .unwrap();
    signals_at(&f, 60_000);
    assert_eq!(
        open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).len(),
        1
    );
    // The turn finishes: closed, and the clock starts again from there.
    f.clock.advance(1_000);
    let s = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.note_completion(&s, 5, true)?;
            tx.set_session_status(&s, SessionStatus::Idle, None, None)
                .map(drop)
        })
        .wait()
        .unwrap();
    signals_at(&f, 60_000);
    assert!(open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).is_empty());
    f.clock.advance(59_000);
    signals_at(&f, 60_000);
    assert!(open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).is_empty());
    f.clock.advance(1_000);
    signals_at(&f, 60_000);
    assert_eq!(
        open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).len(),
        1
    );
}

#[test]
fn idle_stuck_closes_when_a_milestone_arrives() {
    let f = fx();
    let sid = resting_worker(&f);
    f.clock.advance(61_000);
    signals_at(&f, 60_000);
    assert_eq!(
        open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).len(),
        1
    );
    f.clock.advance(1_000);
    f.store
        .write(
            Origin::session(sid.clone(), herd_protocol::Channel::Socket),
            |tx| {
                tx.item_milestone(
                    "demo/a",
                    herd_protocol::Milestone::Draft,
                    herd_store::MilestoneOpts::default(),
                )
                .map(drop)
            },
        )
        .wait()
        .unwrap();
    signals_at(&f, 60_000);
    assert!(open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).is_empty());
}

#[test]
fn report_missing_opens_once_for_a_done_item_with_a_live_worker_and_closes_on_a_report() {
    let f = fx();
    let sid = resting_worker(&f);
    let item_incidents = |f: &Fx| {
        f.store
            .read(|v| v.open_incidents())
            .wait()
            .unwrap()
            .into_iter()
            .filter(|i| i.kind == IncidentKind::ReportMissing.as_str())
            .collect::<Vec<_>>()
    };
    signals_at(&f, i64::MAX);
    assert!(item_incidents(&f).is_empty(), "the item is not done");
    f.store
        .write(Origin::herdd(), |tx| {
            tx.transition_item(
                "demo/a",
                ItemState::Done,
                "test",
                herd_store::model::TransitionData::default(),
            )
            .map(drop)
        })
        .wait()
        .unwrap();
    signals_at(&f, i64::MAX);
    let open = item_incidents(&f);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].subject, "item:demo/a");
    assert_eq!(open[0].item_id.as_deref(), Some("demo/a"));
    // A report is filed: closed, and never opened again (head is empty).
    f.store
        .write(Origin::herdd(), |tx| {
            tx.file_report("demo/a", "done").map(drop)
        })
        .wait()
        .unwrap();
    signals_at(&f, i64::MAX);
    assert!(item_incidents(&f).is_empty());
    let _ = sid;
}

// ------------------------------------------------- one idle_stuck per stuck episode

const STUCK_MS: i64 = 20 * 60_000;

/// A worker herd started and bound, whose item runs.
fn running_worker(f: &Fx) -> String {
    let sid = worker(f, "demo-a");
    bind(f, &sid, "t1", "w1:p1");
    let s = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.start_item_run(&s, None).map(drop)
        })
        .wait()
        .unwrap();
    sid
}

/// One poll of the worker's agent, with the status and `completion_seq` herdr reports.
fn poll(f: &Fx, status: AgentStatus, completion_seq: Option<u64>) {
    poll_in(f, "t1", T0, status, completion_seq);
}

fn poll_in(
    f: &Fx,
    terminal: &str,
    lifetime_started_at: i64,
    status: AgentStatus,
    completion_seq: Option<u64>,
) {
    let mut a = agent(terminal, "w1:p1", Some("demo-a"), status);
    a.completion_seq = completion_seq;
    let mut p = pass(vec![a], lifetime_started_at);
    p.idle_stuck_ms = STUCK_MS;
    run(f, p);
}

/// Every incident of `kind` the session ever had, open or closed, oldest first.
fn incidents_ever(f: &Fx, sid: &str, kind: IncidentKind) -> Vec<herd_store::model::Incident> {
    let s = sid.to_string();
    let mut all: Vec<_> = f
        .store
        .read(move |v| v.incidents_of(None, Some(&s)))
        .wait()
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == kind.as_str())
        .collect();
    all.sort_by_key(|i| i.opened_at);
    all
}

#[test]
fn a_worker_that_rests_works_and_rests_again_opens_one_idle_stuck() {
    // A stuck worker that works for a moment and rests again, round after round, without a
    // milestone, used to open one `session.idle_stuck` per round: the incident closed when
    // the status left resting and opened again at once, because the clock ran from the last
    // milestone. Each round here is a real, short turn (herdr's `completion_seq` rises).
    let f = fx();
    let sid = running_worker(&f);
    f.clock.advance(5_000);
    poll(&f, AgentStatus::Idle, None);
    f.clock.advance(STUCK_MS);
    poll(&f, AgentStatus::Idle, None);
    assert_eq!(
        open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).len(),
        1
    );
    for round in 0..5u64 {
        f.clock.advance(1_000);
        poll(&f, AgentStatus::Working, None);
        f.clock.advance(1_000);
        poll(&f, AgentStatus::Idle, Some(10 + round));
        f.clock.advance(1_000);
        poll(&f, AgentStatus::Idle, Some(10 + round));
    }
    let all = incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck);
    assert_eq!(all.len(), 1, "one signal for the episode: {all:#?}");
    // The finished turn ended the episode; the next one needs the whole limit again.
    assert!(all[0].closed_at.is_some());
    f.clock.advance(STUCK_MS - 2_000);
    poll(&f, AgentStatus::Idle, Some(14));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck).len(),
        1
    );
    f.clock.advance(2_000);
    poll(&f, AgentStatus::Idle, Some(14));
    let all = incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck);
    assert_eq!(all.len(), 2, "{all:#?}");
    assert!(all[1].opened_at - all[0].opened_at >= STUCK_MS);
    // `head` names the episode by when the worker last made progress (its start, then its
    // last finished turn), not by a status time: the same stretch never opens twice.
    let s = session(&f, &sid);
    assert_eq!(all[0].head, s.bound_at.unwrap().to_string());
    assert_eq!(all[1].head, s.last_turn_done_at.unwrap().to_string());
}

#[test]
fn a_status_change_alone_neither_closes_nor_opens_an_idle_stuck() {
    // The statuses herdr shows without a turn behind them, as it sends them: `unknown` while
    // it is unsure, `done` for an `idle` not seen yet, and `blocked` for a dialog before any
    // work. None carries a `completion_seq` and none follows `working`. No progress, so the
    // one incident stays open and no turn is counted.
    let f = fx();
    let sid = running_worker(&f);
    poll(&f, AgentStatus::Idle, None);
    f.clock.advance(STUCK_MS + 1_000);
    poll(&f, AgentStatus::Idle, None);
    for status in [
        AgentStatus::Unknown,
        AgentStatus::Idle,
        AgentStatus::Done,
        AgentStatus::Idle,
        AgentStatus::Blocked,
        AgentStatus::Idle,
    ] {
        f.clock.advance(1_000);
        poll(&f, status, None);
    }
    let all = incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck);
    assert_eq!(all.len(), 1, "{all:#?}");
    assert!(all[0].closed_at.is_none(), "nothing closed it");
    assert!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).is_empty(),
        "no turn finished"
    );
}

#[test]
fn a_moment_of_working_is_a_finished_turn_and_the_next_signal_waits_the_whole_limit() {
    // herdr numbers every rest that follows `working`, so herd cannot tell a moment of
    // `working` (a key the owner typed, a nudge) from a short turn: it is a finished turn.
    // It closes the open incident, and the next one needs the whole limit again, so the
    // signals still come at most once per limit.
    let f = fx();
    let sid = running_worker(&f);
    poll(&f, AgentStatus::Idle, None);
    f.clock.advance(STUCK_MS + 1_000);
    poll(&f, AgentStatus::Idle, None);
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Working, None);
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Done, Some(6));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1
    );
    let all = incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck);
    assert_eq!(all.len(), 1, "{all:#?}");
    assert!(all[0].closed_at.is_some(), "the finished turn closed it");
    f.clock.advance(STUCK_MS - 1_000);
    poll(&f, AgentStatus::Idle, Some(6));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck).len(),
        1
    );
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Idle, Some(6));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck).len(),
        2
    );
}

#[test]
fn a_rest_after_working_whose_number_a_later_change_hid_is_a_finished_turn() {
    // herdr clears `completion_seq` at the agent's next change of state. When a turn ends
    // and the state changes again before herd reads it (working, idle with a number,
    // unknown, idle), herd reads a rest after `working` with no number. herdr numbers every
    // rest that follows work, so that turn finished: it counts, under a herdr that reports
    // numbers too. Once this was read as nothing: the turn raised no `session.turn_done`,
    // and `session.idle_stuck` opened in the very pass in which a long turn ended.
    let f = fx();
    let sid = running_worker(&f);
    poll(&f, AgentStatus::Working, None);
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Idle, Some(3));
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Working, None);
    f.clock.advance(STUCK_MS + 60_000);
    poll(&f, AgentStatus::Idle, None);
    let turns = incidents_ever(&f, &sid, IncidentKind::SessionTurnDone);
    assert_eq!(turns.len(), 2, "{turns:#?}");
    use herd_store::inject::Clock;
    let s = session(&f, &sid);
    assert_eq!(s.last_turn_done_at, Some(f.clock.now_ms()));
    assert_eq!(s.completion_seq, Some(0));
    assert!(
        incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck).is_empty(),
        "the turn just ended: the worker is not stuck"
    );
    // The same rest read again is no second turn, and the limit runs from the turn's end.
    f.clock.advance(STUCK_MS - 1_000);
    poll(&f, AgentStatus::Idle, None);
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        2
    );
    assert!(incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck).is_empty());
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Idle, None);
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck).len(),
        1
    );
    // A stuck worker whose turn is hidden the same way: the turn closes the incident.
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Working, None);
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Done, None);
    let stuck = incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck);
    assert_eq!(stuck.len(), 1, "{stuck:#?}");
    assert!(stuck[0].closed_at.is_some());
}

#[test]
fn a_pane_that_only_moved_keeps_its_number_and_its_turn_counts() {
    // herdr gives a pane a new id when it moves to another workspace. The terminal and the
    // agent in it are the same: nothing was started again and nothing loads a conversation.
    // herd binds the new pane as `restored`, but the agent's stored `completion_seq` stays,
    // and the turn it was in counts when it ends. Once the number was reset as for an agent
    // started again, and that turn was lost.
    let f = fx();
    let sid = running_worker(&f);
    poll(&f, AgentStatus::Working, None);
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Idle, Some(3));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1
    );
    let moved = |status: AgentStatus, seq: Option<u64>| {
        let mut a = agent("t1", "w2:p5", Some("demo-a"), status);
        a.completion_seq = seq;
        let mut p = pass(vec![a], T0);
        p.idle_stuck_ms = STUCK_MS;
        run(&f, p);
    };
    // Moved while it rests: the same number again is nothing.
    f.clock.advance(1_000);
    moved(AgentStatus::Idle, Some(3));
    let s = session(&f, &sid);
    assert_eq!(s.pane_id.as_deref(), Some("w2:p5"));
    assert_eq!(s.terminal_id.as_deref(), Some("t1"));
    assert_eq!(s.completion_seq, Some(3));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1
    );
    // Moved again in the middle of a turn: the turn counts when it ends.
    f.clock.advance(1_000);
    moved(AgentStatus::Working, None);
    let back = |status: AgentStatus, seq: Option<u64>| {
        let mut a = agent("t1", "w3:p2", Some("demo-a"), status);
        a.completion_seq = seq;
        let mut p = pass(vec![a], T0);
        p.idle_stuck_ms = STUCK_MS;
        run(&f, p);
    };
    f.clock.advance(1_000);
    back(AgentStatus::Working, None);
    assert_eq!(session(&f, &sid).pane_id.as_deref(), Some("w3:p2"));
    f.clock.advance(60_000);
    back(AgentStatus::Idle, Some(8));
    use herd_store::inject::Clock;
    let s = session(&f, &sid);
    assert_eq!(s.completion_seq, Some(8));
    assert_eq!(s.last_turn_done_at, Some(f.clock.now_ms()));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        2
    );
}

#[test]
fn a_stuck_session_nudged_twice_gets_at_most_one_idle_stuck_per_limit() {
    // The shape that once made dozens of signals in a day: one worker stuck for hours,
    // polled all the while, typed into twice by `nudge.continue` (each a short turn that
    // reaches no milestone), with status flicker and a reconnect in between.
    let f = fx();
    let sid = running_worker(&f);
    let poll_ms = 30_000;
    let mut seq = 0u64;
    let mut reported: Option<u64> = None;
    let mut nudges = 0;
    let mut turn_ends_in: Option<u32> = None;
    for tick in 0..(4 * STUCK_MS / poll_ms) {
        f.clock.advance(poll_ms);
        let status = match turn_ends_in {
            Some(0) => {
                // The nudge's turn ends: a finished turn, no milestone.
                seq += 1;
                reported = Some(seq);
                turn_ends_in = None;
                AgentStatus::Done
            }
            Some(n) => {
                turn_ends_in = Some(n - 1);
                AgentStatus::Working
            }
            // herdr is unsure for one poll now and then.
            None if tick % 7 == 3 => AgentStatus::Unknown,
            None => AgentStatus::Idle,
        };
        if tick == 100 {
            // herd reconnects to the same herdr: statuses are unknown until the next poll.
            f.store
                .write(Origin::herdd(), super::unknown_statuses)
                .wait()
                .unwrap();
        }
        poll(
            &f,
            status.clone(),
            if status == AgentStatus::Working {
                None
            } else {
                reported
            },
        );
        // herdd files one `nudge.continue` per open incident; `[caps]` lets two be typed.
        let open = open_incidents(&f, &sid, IncidentKind::SessionIdleStuck);
        let resting = matches!(status, AgentStatus::Idle | AgentStatus::Done);
        if !open.is_empty() && turn_ends_in.is_none() && nudges < 2 && resting {
            nudges += 1;
            turn_ends_in = Some(1);
        }
    }
    assert_eq!(nudges, 2);
    let all = incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck);
    for pair in all.windows(2) {
        assert!(
            pair[1].opened_at - pair[0].opened_at >= STUCK_MS,
            "two signals within one limit: {all:#?}"
        );
    }
    // Four limits passed: the first episode, one after each nudge, and no more.
    assert_eq!(all.len(), 3, "{all:#?}");
}

#[test]
fn a_reconnect_with_the_same_completion_seq_is_no_finished_turn() {
    // herd loses herdr and finds it again (or herdd restarts): the pane, the agent and its
    // `completion_seq` are as they were. Nothing finished, so no `session.turn_done`, and
    // the stuck episode goes on: nothing closes, nothing new opens.
    let f = fx();
    let sid = running_worker(&f);
    poll(&f, AgentStatus::Working, None);
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Done, Some(7));
    f.clock.advance(STUCK_MS + 1_000);
    poll(&f, AgentStatus::Idle, Some(7));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1
    );
    assert_eq!(
        open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).len(),
        1
    );
    for _ in 0..3 {
        f.clock.advance(5_000);
        f.store
            .write(Origin::herdd(), super::unknown_statuses)
            .wait()
            .unwrap();
        use herd_store::inject::Clock;
        let lifetime = f.clock.now_ms();
        f.clock.advance(1_000);
        poll_in(&f, "t1", lifetime, AgentStatus::Idle, Some(7));
    }
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1,
        "no turn finished"
    );
    let stuck = incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck);
    assert_eq!(stuck.len(), 1, "{stuck:#?}");
    assert!(stuck[0].closed_at.is_none());
}

/// A worker that finished one turn, then a herdr restart: statuses unknown and a new
/// lifetime. Returns the session and the lifetime's start.
fn worker_before_a_restore(f: &Fx) -> (String, i64) {
    let sid = running_worker(f);
    poll(f, AgentStatus::Working, None);
    f.clock.advance(1_000);
    poll(f, AgentStatus::Done, Some(7));
    assert_eq!(
        incidents_ever(f, &sid, IncidentKind::SessionTurnDone).len(),
        1
    );
    f.clock.advance(5_000);
    f.store
        .write(Origin::herdd(), super::unknown_statuses)
        .wait()
        .unwrap();
    use herd_store::inject::Clock;
    (sid, f.clock.now_ms())
}

#[test]
fn a_restored_pane_that_works_for_a_moment_is_no_finished_turn() {
    // herdr restarts and restores the pane: a new terminal, and the agent shows `working`
    // while it loads its conversation, then `idle`. herdr 0.9.5 gives that rest a
    // `completion_seq`, as for any agent it saw working (its counter started again, so the
    // number is small). Nothing was done: the first rest herd reads after a restored binding
    // is taken as it is.
    let f = fx();
    let (sid, lifetime) = worker_before_a_restore(&f);
    let done_at = session(&f, &sid).last_turn_done_at;
    for (status, seq) in [
        (AgentStatus::Unknown, None),
        (AgentStatus::Working, None),
        (AgentStatus::Idle, Some(2)),
    ] {
        f.clock.advance(1_000);
        poll_in(&f, "t9", lifetime, status, seq);
    }
    let s = session(&f, &sid);
    assert_eq!(s.terminal_id.as_deref(), Some("t9"));
    assert_eq!(s.completion_seq, Some(2));
    assert_eq!(s.last_turn_done_at, done_at);
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1,
        "the restore finished no turn"
    );
    // The first real turn after the restore counts.
    f.clock.advance(1_000);
    poll_in(&f, "t9", lifetime, AgentStatus::Working, None);
    f.clock.advance(1_000);
    poll_in(&f, "t9", lifetime, AgentStatus::Done, Some(4));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        2
    );
}

#[test]
fn a_restored_pane_that_answers_a_dialog_before_it_loads_is_no_finished_turn() {
    // The restored agent stops at a dialog first (`blocked`), then loads and rests. herd
    // still waits for the first rest.
    let f = fx();
    let (sid, lifetime) = worker_before_a_restore(&f);
    for (status, seq) in [
        (AgentStatus::Blocked, None),
        (AgentStatus::Working, None),
        (AgentStatus::Done, Some(3)),
    ] {
        f.clock.advance(1_000);
        poll_in(&f, "t9", lifetime, status, seq);
    }
    assert_eq!(session(&f, &sid).completion_seq, Some(3));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1
    );
}

#[test]
fn a_restored_pane_that_comes_up_resting_counts_its_next_turn() {
    // The restored agent is at rest when herd first reads it, with no number. That reading
    // is the first rest, so the turn after it counts.
    let f = fx();
    let (sid, lifetime) = worker_before_a_restore(&f);
    f.clock.advance(1_000);
    poll_in(&f, "t9", lifetime, AgentStatus::Idle, None);
    assert_eq!(session(&f, &sid).completion_seq, Some(0));
    f.clock.advance(1_000);
    poll_in(&f, "t9", lifetime, AgentStatus::Working, None);
    f.clock.advance(1_000);
    poll_in(&f, "t9", lifetime, AgentStatus::Idle, Some(2));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        2
    );
}

#[test]
fn a_restored_pane_under_a_herdr_without_completion_seq_is_no_finished_turn() {
    // A herdr that reports no `completion_seq` is read by status, and a restored agent that
    // loads its conversation looks like a turn there too. The first rest after a restored
    // binding is no finished turn under any herdr.
    let f = fx();
    let sid = running_worker(&f);
    poll(&f, AgentStatus::Working, None);
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Done, None);
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1
    );
    f.clock.advance(5_000);
    f.store
        .write(Origin::herdd(), super::unknown_statuses)
        .wait()
        .unwrap();
    use herd_store::inject::Clock;
    let lifetime = f.clock.now_ms();
    for status in [AgentStatus::Working, AgentStatus::Idle] {
        f.clock.advance(1_000);
        poll_in(&f, "t9", lifetime, status, None);
    }
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1,
        "the restore finished no turn"
    );
    for status in [AgentStatus::Working, AgentStatus::Idle] {
        f.clock.advance(1_000);
        poll_in(&f, "t9", lifetime, status, None);
    }
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        2
    );
}

#[test]
fn a_herdr_without_completion_seq_is_read_by_status_as_before() {
    // A herdr from before 0.9.2 reports no `completion_seq` on any row. herd must keep
    // working with it: resting after `working` is a finished turn, which opens
    // `session.turn_done` and ends a stuck episode, and the next episode still needs the
    // whole limit.
    let f = fx();
    let sid = running_worker(&f);
    poll(&f, AgentStatus::Idle, None);
    f.clock.advance(STUCK_MS + 1_000);
    poll(&f, AgentStatus::Idle, None);
    assert_eq!(
        open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).len(),
        1
    );
    for round in 0..4 {
        f.clock.advance(1_000);
        poll(&f, AgentStatus::Working, None);
        if round == 0 {
            // The status alone closes nothing.
            assert_eq!(
                open_incidents(&f, &sid, IncidentKind::SessionIdleStuck).len(),
                1
            );
        }
        f.clock.advance(1_000);
        poll(&f, AgentStatus::Done, None);
        f.clock.advance(1_000);
        poll(&f, AgentStatus::Idle, None);
        assert_eq!(
            open_incidents(&f, &sid, IncidentKind::SessionTurnDone).len(),
            1
        );
        // `unknown` and back is no turn.
        f.clock.advance(1_000);
        poll(&f, AgentStatus::Unknown, None);
        f.clock.advance(1_000);
        poll(&f, AgentStatus::Idle, None);
    }
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        4
    );
    let stuck = incidents_ever(&f, &sid, IncidentKind::SessionIdleStuck);
    assert_eq!(stuck.len(), 1, "{stuck:#?}");
    assert!(
        stuck[0].closed_at.is_some(),
        "the first finished turn closed it"
    );
}

#[test]
fn a_turn_that_starts_and_ends_between_two_polls_is_a_finished_turn() {
    // herd never sees `working`: the status is `idle` in both polls, and only the number
    // differs. One `session.turn_done` is open at a time.
    let f = fx();
    let sid = running_worker(&f);
    poll(&f, AgentStatus::Working, None);
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Idle, Some(4));
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Idle, Some(9));
    let all = incidents_ever(&f, &sid, IncidentKind::SessionTurnDone);
    assert_eq!(all.len(), 2, "{all:#?}");
    assert_eq!(
        open_incidents(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1
    );
    let s = session(&f, &sid);
    assert_eq!(s.completion_seq, Some(9));
    assert_eq!(s.last_turn_done_at, Some(T0 + 2_000));
    // `idle` to `done` and back, the number unchanged: nothing.
    for status in [AgentStatus::Done, AgentStatus::Idle] {
        f.clock.advance(1_000);
        poll(&f, status, Some(9));
    }
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        2
    );
    assert_eq!(session(&f, &sid).last_turn_done_at, Some(T0 + 2_000));
}

#[test]
fn the_first_reading_of_an_agent_herd_did_not_start_is_no_finished_turn() {
    // An agent herd first sees at rest after a turn it never watched: the owner's own
    // agent, a restored pane, a session from before herd kept the number. Its
    // `completion_seq` is taken as it is; only the next rise is a finished turn.
    let f = fx();
    let mut a = agent("t5", "w1:p5", Some("helper"), AgentStatus::Done);
    a.completion_seq = Some(41);
    run(&f, pass(vec![a.clone()], T0));
    let sid = sessions(&f)
        .into_iter()
        .find(|s| s.pane_id.as_deref() == Some("w1:p5"))
        .expect("an unmanaged row")
        .id;
    assert_eq!(session(&f, &sid).completion_seq, Some(41));
    assert!(incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).is_empty());
    f.clock.advance(1_000);
    a.completion_seq = Some(44);
    run(&f, pass(vec![a], T0));
    assert_eq!(
        incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).len(),
        1
    );

    // A worker's row found again in its pane under another terminal, with another number.
    let wid = running_worker(&f);
    poll(&f, AgentStatus::Working, None);
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Idle, Some(50));
    assert_eq!(
        incidents_ever(&f, &wid, IncidentKind::SessionTurnDone).len(),
        1
    );
    use herd_store::inject::Clock;
    f.clock.advance(1_000);
    let lifetime = f.clock.now_ms();
    f.clock.advance(1_000);
    poll_in(&f, "t8", lifetime, AgentStatus::Idle, Some(63));
    assert_eq!(session(&f, &wid).terminal_id.as_deref(), Some("t8"));
    assert_eq!(session(&f, &wid).completion_seq, Some(63));
    assert_eq!(
        incidents_ever(&f, &wid, IncidentKind::SessionTurnDone).len(),
        1,
        "a restore finished no turn"
    );
}

#[test]
fn a_turn_that_ends_while_the_close_runs_or_after_a_failed_call_moves_no_clock() {
    // herd's Pi extension reported the model call as failed: herdr's finished turn is the
    // failure, not progress, so it neither opens `session.turn_done` nor restarts the stuck
    // clock.
    let f = fx();
    let sid = running_worker(&f);
    poll(&f, AgentStatus::Working, None);
    let s = sid.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.open_incident(
                IncidentKind::SessionTurnFailed,
                &format!("session:{s}"),
                "1",
                Subject::session(&s),
                IncidentSource::Report,
            )
            .map(drop)
        })
        .wait()
        .unwrap();
    f.clock.advance(1_000);
    poll(&f, AgentStatus::Done, Some(6));
    let s = session(&f, &sid);
    assert_eq!((s.completion_seq, s.last_turn_done_at), (Some(6), None));
    assert!(incidents_ever(&f, &sid, IncidentKind::SessionTurnDone).is_empty());
}

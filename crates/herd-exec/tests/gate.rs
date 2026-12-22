//! The typing gate (harness.md T1 to T6) on the fake herdr: every check is made again right
//! before typing, and nothing is typed when one fails. Also the version probe's cache.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use herd_exec::gate::{self, Exit, Pre, Typed};
use herd_exec::{BinaryId, ProcessVersionProbe, VersionProbe};
use herd_protocol::{IncidentKind, SessionStatus};
use herd_store::model::{IncidentSource, Origin, Subject};
use herdr_client::fake::{PromptPlan, Reply};
use herdr_client::AgentStatus;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_a_working_agent_is_never_typed_into() {
    let f = fx().await;
    // The composer looks empty, but herdr says working: held, nothing typed.
    f.status(AgentStatus::Working);
    assert!(
        matches!(gate::precheck(&f.exec, &f.session).await, Pre::Held(w) if w.contains("not resting"))
    );
    assert!(matches!(
        gate::type_once(&f.exec, &f.session, "go").await,
        Typed::Held(_)
    ));
    assert!(matches!(
        gate::type_exit(&f.exec, &f.session, "/exit", Duration::from_millis(200)).await,
        Exit::Held(_)
    ));
    assert_eq!(f.prompts(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_and_composer_are_read_again_after_the_precheck() {
    let f = fx().await;
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Ready { .. }
    ));
    // A turn starts between the precheck and typing.
    f.status(AgentStatus::Working);
    assert!(matches!(
        gate::type_once(&f.exec, &f.session, "go").await,
        Typed::Held(_)
    ));
    // Resting again, but a draft appeared in the composer.
    f.status(AgentStatus::Idle);
    f.screen("idle-unsent");
    assert!(
        matches!(gate::type_once(&f.exec, &f.session, "go").await, Typed::Held(w) if w.contains("composer"))
    );
    assert_eq!(f.prompts(), 0);
    // Empty again: typed once, the turn start seen.
    f.screen("idle-empty");
    assert_eq!(
        gate::type_once(&f.exec, &f.session, "go").await,
        Typed::Typed
    );
    assert_eq!(f.prompts(), 1);
    assert_eq!(f.row().await.status, SessionStatus::Working);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_blocked_opened_after_the_precheck_stops_typing() {
    let f = fx().await;
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Ready { .. }
    ));
    let sid = f.session.id.clone();
    f.store
        .write(Origin::herdd(), move |tx| {
            tx.open_incident(
                IncidentKind::SessionBlocked,
                &format!("session:{sid}"),
                "1",
                Subject::session(&sid),
                IncidentSource::Report,
            )
            .map(drop)
        })
        .await
        .unwrap();
    // herdr still says idle (it cannot see the hook's request): T1 on a fresh row holds.
    assert!(
        matches!(gate::type_once(&f.exec, &f.session, "go").await, Typed::Held(w) if w.contains("blocked"))
    );
    assert_eq!(f.prompts(), 0);
}

/// Every typing step on `row`: held, and nothing read from or typed into `pane` since `from`.
/// The gate sees another agent in the row's pane while the binding is current: the precheck
/// holds with `why`, the row ends lost with a notice, and nothing is read, typed or closed,
/// then or later.
async fn disowned(f: &Fx, row: &herd_store::model::Session, from: usize, why: &str) {
    let pre = gate::precheck(&f.exec, row).await;
    assert!(matches!(&pre, Pre::Held(w) if w.contains(why)), "{pre:?}");
    assert_eq!(f.row().await.state, herd_protocol::SessionState::Lost);
    assert!(f.notices().await.iter().any(|n| n.contains(why)));
    let typed = gate::type_once(&f.exec, row, "go").await;
    assert!(matches!(&typed, Typed::Held(_)), "{typed:?}");
    let exit = gate::type_exit(&f.exec, row, "/exit", Duration::from_millis(200)).await;
    assert!(matches!(&exit, Exit::Held(_)), "{exit:?}");
    assert_eq!(f.touched(&f.pane, from), Vec::<String>::new());
}

async fn never_touched(f: &Fx, row: &herd_store::model::Session, from: usize, why: &str) {
    let pre = gate::precheck(&f.exec, row).await;
    assert!(matches!(&pre, Pre::Held(w) if w.contains(why)), "{pre:?}");
    let typed = gate::type_once(&f.exec, row, "go").await;
    assert!(
        matches!(&typed, Typed::Held(w) if w.contains(why)),
        "{typed:?}"
    );
    let exit = gate::type_exit(&f.exec, row, "/exit", Duration::from_millis(200)).await;
    assert!(
        matches!(&exit, Exit::Held(w) if w.contains(why)),
        "{exit:?}"
    );
    assert_eq!(f.touched(&f.pane, from), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_terminal_in_the_pane_is_not_the_session() {
    let f = fx().await;
    // After a herdr restart the pane id is reused by another agent: the row's terminal is
    // not the one in the pane. The pane holds an agent with the row's name and kind, so the
    // terminal is all that tells them apart.
    f.rebind_to("t-from-an-earlier-lifetime").await;
    let row = f.row().await;
    disowned(&f, &row, f.mark(), "terminal").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_typed_within_the_reconnect_grace() {
    let f = fx().await;
    // Within the grace of a herdr lifetime that began after the row was bound: the stored
    // pane and terminal may be ids of the earlier lifetime, now the owner's agent's. Here
    // they even match the agent in the pane: only the grace tells.
    f.access.settled.store(false, Ordering::SeqCst);
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    never_touched(&f, &f.session, f.mark(), "grace").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_binding_is_never_read_or_typed_into() {
    // Order 2c re-bound the row, `restored`, to the agent in its pane: herd did not start
    // that agent (it may be the owner's). Everything else matches it: the terminal, the
    // name, the kind, an idle status and an empty composer. T1 alone refuses it.
    let f = fx().await;
    f.restore().await;
    let row = f.row().await;
    never_touched(&f, &row, f.mark(), "restored").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unmanaged_row_is_never_read_or_typed_into() {
    // A row with no role (an agent herd found, not started), bound to that agent.
    let f = fx().await;
    let (sid, pane, t) = (f.session.id.clone(), f.pane.clone(), f.terminal.clone());
    let row = f
        .store
        .write(herd_store::model::Origin::herdd(), move |tx| {
            tx.end_session(&sid, herd_store::model::SessionEnd::Exited, "test")?;
            let mut new = herd_store::model::NewSession::new("claude", None);
            new.name = Some("demo-a".into());
            let s = tx.create_session(new)?;
            tx.bind_session(&s.id, &t, &pane, false)?;
            Ok::<_, herd_store::Error>(tx.session(&s.id)?.unwrap())
        })
        .await
        .unwrap();
    never_touched(&f, &row, f.mark(), "unmanaged").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_agent_in_the_sessions_terminal_is_never_read_or_typed_into() {
    // herd's agent exits and someone starts another agent in herd's pane before any poll
    // sees the pane empty. herdr keeps the pane's terminal, so the terminal matches.
    let f = fx().await;
    f.swap_agent(None, "claude");
    disowned(&f, &f.session, f.mark(), "another agent").await;
    // The same with herd's name but another kind of agent.
    let f = fx().await;
    f.swap_agent(Some("demo-a"), "codex");
    disowned(&f, &f.session, f.mark(), "kind").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_agent_after_the_prompt_is_never_touched_again() {
    // The prompt was taken, and before the turn start shows another agent holds the pane:
    // no turn is claimed and nothing more is done.
    let f = fx().await;
    f.fake.on_agent_prompt(PromptPlan::NoTurn);
    let real = f.agent_reply().await;
    let mut other = f.fake.client().agent_get(&f.pane).await.unwrap();
    other.name = None;
    // The typing step's two fresh reads (before and after the composer), then the turn wait.
    f.fake.script("agent.get", real.clone());
    f.fake.script("agent.get", real);
    f.fake.script(
        "agent.get",
        Reply::Result(serde_json::json!({"type": "agent_info", "agent": other})),
    );
    let r = gate::type_once(&f.exec, &f.session, "go").await;
    assert!(
        matches!(&r, Typed::Unknown(w) if w.contains("another agent")),
        "{r:?}"
    );
    assert!(f.row().await.composer_dirty);
    assert_eq!(f.row().await.state, herd_protocol::SessionState::Lost);
    // After an exit line: another agent in the same terminal is not the agent leaving.
    let f = fx().await;
    f.fake.on_agent_prompt(PromptPlan::NoTurn);
    let real = f.agent_reply().await;
    let mut other = f.fake.client().agent_get(&f.pane).await.unwrap();
    other.name = None;
    f.fake.script("agent.get", real.clone());
    f.fake.script("agent.get", real);
    f.fake.script(
        "agent.get",
        Reply::Result(serde_json::json!({"type": "agent_info", "agent": other})),
    );
    let r = gate::type_exit(&f.exec, &f.session, "/bye", Duration::from_millis(400)).await;
    assert!(
        matches!(&r, Exit::Replaced(w) if w.contains("another agent")),
        "{r:?}"
    );
    assert_eq!(f.row().await.state, herd_protocol::SessionState::Lost);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pane_id_reused_after_the_checks_gets_no_keystroke() {
    // Every check passed, and right after the composer check herd's pane is closed and its
    // id given to a new pane where an agent of the same kind runs, idle, composer empty. The
    // check right before typing names herd's agent by its name: herdr has no agent by that
    // name any more, the new pane holds another agent, and the row ends with nothing typed.
    let f = fx().await;
    let (fake, pane) = (f.fake.clone(), f.pane.clone());
    let idle = screen("idle-empty");
    *f.composer.after_check.lock().unwrap() = Some(Box::new(move |_| {
        fake.with_model(|m| {
            assert!(m.reopen_pane(&pane));
            assert!(m.add_agent(&pane, None, "claude", AgentStatus::Idle));
            assert!(m.set_screen(&pane, &idle));
        });
    }));
    let typed = gate::type_once(&f.exec, &f.session, "go").await;
    assert!(
        matches!(&typed, Typed::Held(w) if w.contains("another agent")),
        "{typed:?}"
    );
    assert_eq!(f.prompts(), 0);
    assert_eq!(f.row().await.state, herd_protocol::SessionState::Lost);
    // The same, and herdr's answer to that last check is stale (it still shows herd's agent):
    // the keystrokes name herd's agent, which herdr no longer has, and nothing reaches the
    // new pane.
    let f = fx().await;
    let (fake, pane) = (f.fake.clone(), f.pane.clone());
    let real = f.agent_reply().await;
    let idle = screen("idle-empty");
    *f.composer.after_check.lock().unwrap() = Some(Box::new(move |_| {
        fake.script("agent.get", real.clone());
        fake.with_model(|m| {
            assert!(m.reopen_pane(&pane));
            assert!(m.add_agent(&pane, None, "claude", AgentStatus::Idle));
            assert!(m.set_screen(&pane, &idle));
        });
    }));
    let typed = gate::type_once(&f.exec, &f.session, "go").await;
    assert!(matches!(&typed, Typed::Held(_)), "{typed:?}");
    let keys = f.fake.with_model(|m| m.keys(&f.pane).map(|k| k.to_vec()));
    assert_eq!(keys, Some(Vec::new()), "the new pane got keystrokes");
    assert_eq!(
        f.fake.with_model(|m| m.screen(&f.pane).map(str::to_string)),
        Some(screen("idle-empty")),
        "the new pane got the prompt"
    );
    let prompts = f.fake.requests();
    let p = prompts.iter().find(|r| r.method == "agent.prompt").unwrap();
    assert_eq!(p.params["target"], "demo-a");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_answer_before_the_keystrokes_is_asked_again() {
    // The check right before typing is answered after 0.7 s with herd's agent as it was.
    // Meanwhile herd's pane closed and herdr gave its id to a new pane where an agent with
    // herd's exact name and kind runs (another terminal). herd asks again, sees the other
    // terminal, ends the row and types nothing.
    let f = fx().await;
    let (fake, pane) = (f.fake.clone(), f.pane.clone());
    let real = f.agent_reply().await;
    let idle = screen("idle-empty");
    *f.composer.after_check.lock().unwrap() = Some(Box::new(move |_| {
        fake.script(
            "agent.get",
            Reply::Delay(Duration::from_millis(700), Box::new(real.clone())),
        );
        let (fake, pane, idle) = (fake.clone(), pane.clone(), idle.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            fake.with_model(|m| {
                assert!(m.reopen_pane(&pane));
                assert!(m.add_agent(&pane, Some("demo-a"), "claude", AgentStatus::Idle));
                assert!(m.set_screen(&pane, &idle));
            });
        });
    }));
    let typed = gate::type_once(&f.exec, &f.session, "go").await;
    assert!(
        matches!(&typed, Typed::Held(w) if w.contains("terminal")),
        "{typed:?}"
    );
    assert_eq!(f.prompts(), 0);
    assert_eq!(f.row().await.state, herd_protocol::SessionState::Lost);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn herdr_typing_into_another_agent_ends_the_row() {
    // herdr answers `agent.prompt` with the agent it typed into, and that is not herd's
    // agent: nothing more is done to that pane, the composer is marked, the row ends.
    let f = fx().await;
    let mut other = f.fake.client().agent_get(&f.pane).await.unwrap();
    other.name = Some("mine".into());
    f.fake.script(
        "agent.prompt",
        Reply::Result(serde_json::json!({"type": "agent_prompted", "agent": other})),
    );
    let r = gate::type_once(&f.exec, &f.session, "go").await;
    assert!(
        matches!(&r, Typed::Unknown(w) if w.contains("another agent")),
        "{r:?}"
    );
    assert!(f.row().await.composer_dirty);
    assert_eq!(f.row().await.state, herd_protocol::SessionState::Lost);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_bound_in_this_herdr_lifetime_is_typed_into_within_the_grace() {
    // Live smoke, second run: herdd had just connected, the grace held the first prompt of
    // a session herd had bound seconds after the connection. Its terminal id comes from the
    // herdr that answers, so the grace says nothing about it.
    let f = fx().await;
    f.access.settled.store(false, Ordering::SeqCst);
    *f.access.since.lock().unwrap() = Some(f.session.bound_at.unwrap() - 1);
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Ready { .. }
    ));
    assert_eq!(
        gate::type_once(&f.exec, &f.session, "go").await,
        Typed::Typed
    );
    assert_eq!(f.prompts(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exit_line_succeeds_when_the_agent_leaves() {
    let f = fx().await;
    let r = gate::type_exit(&f.exec, &f.session, "/exit", Duration::from_millis(2000)).await;
    assert_eq!(r, Exit::Left);
    assert_eq!(f.prompts(), 1);
    // A line the agent does not leave on: still listed after the timeout.
    let f = fx().await;
    f.fake.on_agent_prompt(PromptPlan::NoTurn);
    let r = gate::type_exit(&f.exec, &f.session, "/bye", Duration::from_millis(200)).await;
    assert_eq!(r, Exit::StillListed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_error_while_waiting_for_the_exit_is_not_the_agent_leaving() {
    // One `server_unavailable` answer while the agent is still listed: no information, keep
    // waiting; the agent never leaves, so it is still listed at the deadline.
    let f = fx().await;
    f.fake.on_agent_prompt(PromptPlan::NoTurn);
    let real = f.agent_reply().await;
    // The typing step's two fresh reads (before and after the composer).
    f.fake.script("agent.get", real.clone());
    f.fake.script("agent.get", real);
    f.fake.script(
        "agent.get",
        Reply::error("server_unavailable", "herdr is shutting down"),
    );
    f.fake
        .script("agent.get", Reply::error("internal_error", "try again"));
    let r = gate::type_exit(&f.exec, &f.session, "/bye", Duration::from_millis(400)).await;
    assert_eq!(r, Exit::StillListed);
    assert_eq!(f.prompts(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_terminal_after_the_exit_line_is_not_the_agent_leaving() {
    let f = fx().await;
    f.fake.on_agent_prompt(PromptPlan::NoTurn);
    let real = f.agent_reply().await;
    let mut other = f.fake.client().agent_get(&f.pane).await.unwrap();
    other.terminal_id = "t-someone-else".into();
    f.fake.script("agent.get", real.clone());
    f.fake.script("agent.get", real);
    f.fake.script(
        "agent.get",
        Reply::Result(serde_json::json!({"type": "agent_info", "agent": other})),
    );
    let r = gate::type_exit(&f.exec, &f.session, "/bye", Duration::from_millis(400)).await;
    assert!(
        matches!(&r, Exit::Replaced(w) if w.contains("t-someone-else")),
        "{r:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_answer_to_an_exit_line_is_unknown_and_marks_the_composer() {
    let f = fx().await;
    f.fake.on_agent_prompt(PromptPlan::DropConnection);
    let r = gate::type_exit(&f.exec, &f.session, "/exit", Duration::from_millis(500)).await;
    assert!(matches!(r, Exit::Unknown(_)), "{r:?}");
    assert_eq!(f.prompts(), 1);
    assert!(f.row().await.composer_dirty);
    // Nothing more is typed into it.
    assert!(matches!(
        gate::type_once(&f.exec, &f.session, "go").await,
        Typed::Held(_)
    ));
    assert_eq!(f.prompts(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_untested_version_is_refused_no_composer() {
    // The binary on disk is not the tested version: never typed (T2, fail closed).
    let f = fx_with("2.1.300", None).await;
    assert_eq!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Refused("no_composer".into())
    );
    assert!(
        matches!(gate::type_once(&f.exec, &f.session, "go").await, Typed::Held(w) if w == "no_composer")
    );
    assert_eq!(f.prompts(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_2_1_351_is_typed_into_and_2_1_330_is_no_longer_the_tested_version() {
    // The built-in manifest names 2.1.351: a session on it passes the version rule, and its
    // empty composer (a 2.1.351 capture) is typed into. 2.1.330, the version the manifest named
    // before, is now refused like any version the manifest does not name, though its patterns
    // stay built in for an override.
    assert_eq!(CLAUDE, "2.1.351");
    let f = fx_with("2.1.351", None).await;
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Ready { version, .. } if version == "2.1.351"
    ));
    assert_eq!(
        gate::type_once(&f.exec, &f.session, "go").await,
        Typed::Typed
    );
    assert_eq!(f.prompts(), 1);
    let g = fx_with("2.1.330", None).await;
    assert_eq!(
        gate::precheck(&g.exec, &g.session).await,
        Pre::Refused("no_composer".into())
    );
    assert!(herd_composer::knows("claude", "2.1.330"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_keeps_the_version_it_was_started_with() {
    // The binary on disk updated itself to an untested version after the
    // start. The row keeps the version it started with, so typing still checks the tested
    // composer set instead of failing closed (and a close does not turn into a pane kill).
    let f = fx_with("2.1.331", Some(CLAUDE)).await;
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Ready { version, .. } if version == CLAUDE
    ));
    assert_eq!(
        gate::type_once(&f.exec, &f.session, "go").await,
        Typed::Typed
    );
    // A row without a stored version (herd did not start it) uses the binary on disk now.
    let g = fx_with("2.1.331", None).await;
    assert_eq!(
        gate::precheck(&g.exec, &g.session).await,
        Pre::Refused("no_composer".into())
    );
    // The probe changes back: the same row is typed into again (nothing was cached).
    g.versions.set("claude", CLAUDE);
    assert!(matches!(
        gate::precheck(&g.exec, &g.session).await,
        Pre::Ready { .. }
    ));
}

#[test]
fn the_version_probe_probes_again_when_the_binary_changes() {
    let dir = herd_testkit::test_dir();
    let bin = dir.path().join("claude");
    let write = |v: &str| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&bin, format!("#!/bin/sh\necho \"{v} (Claude Code)\"\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    write("2.1.325");
    let mut m = herd_profile::harness::Manifests::builtin()
        .get("claude")
        .unwrap()
        .clone();
    m.herdr_kind = bin.to_string_lossy().into_owned();
    let probe = ProcessVersionProbe::new();
    assert_eq!(probe.version(&m).as_deref(), Some("2.1.325"));
    let first = BinaryId::resolve(&m.herdr_kind).unwrap();
    // A background update replaces the binary: the next probe sees the new version.
    std::thread::sleep(Duration::from_millis(20));
    write("2.1.330-beta");
    assert_ne!(BinaryId::resolve(&m.herdr_kind).unwrap(), first);
    // the build suffix is part of the version (`first_version`), so a prerelease is not the
    // tested release either
    assert_eq!(probe.version(&m).as_deref(), Some("2.1.330-beta"));
}

/// herdr lists the pane's agent with its name and `agent: null`, as herdr 0.9.5 lists Codex
/// 0.154.0 while it starts and while it shuts down.
fn hide_kind(f: &Fx) {
    let p = f.pane.clone();
    assert!(f
        .fake
        .with_model(move |m| m.set_agent_kind_reported(&p, false)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn herds_agent_with_no_kind_is_waited_for_not_typed_into_or_disowned() {
    // herd's agent in the row's pane and terminal, with the row's name, in this herdr
    // lifetime, listed with no kind: herd's agent starting or leaving. Typing is held, the row
    // stays live, nothing is read or typed.
    let f = fx().await;
    hide_kind(&f);
    let from = f.mark();
    let pre = gate::precheck(&f.exec, &f.session).await;
    assert!(
        matches!(&pre, Pre::Held(w) if w.contains("no kind")),
        "{pre:?}"
    );
    let typed = gate::type_once(&f.exec, &f.session, "go").await;
    assert!(
        matches!(&typed, Typed::Held(w) if w.contains("no kind")),
        "{typed:?}"
    );
    assert_eq!(f.touched(&f.pane, from), Vec::<String>::new());
    assert_eq!(f.row().await.state, herd_protocol::SessionState::Live);
    assert!(f.notices().await.is_empty());
    // The kind shows (the manifest's): ready again.
    let p = f.pane.clone();
    f.fake
        .with_model(move |m| m.set_agent_kind_reported(&p, true));
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Ready { .. }
    ));
    // The same after a herdd restart: the row was bound before the connection that answers
    // now. herdr never gives a terminal id out again, so the row's terminal in herdr's answer
    // is this herdr's: still herd's agent, waited for and never disowned.
    let f = fx().await;
    hide_kind(&f);
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    let from = f.mark();
    let pre = gate::precheck(&f.exec, &f.session).await;
    assert!(
        matches!(&pre, Pre::Held(w) if w.contains("no kind")),
        "{pre:?}"
    );
    assert_eq!(f.touched(&f.pane, from), Vec::<String>::new());
    assert_eq!(f.row().await.state, herd_protocol::SessionState::Live);
    assert!(f.notices().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_binding_from_before_a_herdd_restart_is_current_once_herdr_lists_its_terminal() {
    // herdd restarted: the connection began after the row was bound, and herdr is within its
    // reconnect grace. Until herdr lists the row's terminal, nothing is read or typed.
    let f = fx().await;
    f.access.settled.store(false, Ordering::SeqCst);
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    let from = f.mark();
    let pre = gate::precheck(&f.exec, &f.session).await;
    assert!(
        matches!(&pre, Pre::Held(w) if w.contains("reconnect grace")),
        "{pre:?}"
    );
    assert_eq!(f.touched(&f.pane, from), Vec::<String>::new());
    // herdr lists it: the same terminal in the same herdr, current within the grace.
    let terminal = f.session.terminal_id.clone().unwrap();
    f.access.terminals.lock().unwrap().insert(terminal);
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Ready { .. }
    ));
    // Another terminal listed is not the row's: a herdr restart gave the pane a new one.
    let f = fx().await;
    f.access.settled.store(false, Ordering::SeqCst);
    *f.access.since.lock().unwrap() = Some(now() + 60_000);
    f.access
        .terminals
        .lock()
        .unwrap()
        .insert("t-of-a-new-herdr".into());
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Held(w) if w.contains("reconnect grace")
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_with_no_kind_is_foreign_outside_the_rows_name_and_terminal() {
    // Another name in the row's terminal, no kind: another agent.
    let f = fx().await;
    f.swap_agent(Some("mine"), "claude");
    hide_kind(&f);
    disowned(&f, &f.session, f.mark(), "another agent").await;
    // No name, no kind: the same.
    let f = fx().await;
    f.swap_agent(None, "claude");
    hide_kind(&f);
    disowned(&f, &f.session, f.mark(), "another agent").await;
    // The row's name and no kind, but another terminal than the row's.
    let f = fx().await;
    hide_kind(&f);
    f.rebind_to("t-from-an-earlier-lifetime").await;
    let row = f.row().await;
    disowned(&f, &row, f.mark(), "terminal").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_exit_wait_holds_while_herds_agent_leaves_with_no_kind() {
    // The exit line went out; herdr lists herd's agent with no kind for a while, then not at
    // all: the agent left.
    let f = fx().await;
    f.fake.set_kind_lag(herdr_client::fake::KindLag {
        at_start: Duration::ZERO,
        at_exit: Duration::from_millis(500),
    });
    let r = gate::type_exit(&f.exec, &f.session, "/exit", Duration::from_secs(3)).await;
    assert_eq!(r, Exit::Left);
    assert_eq!(f.row().await.state, herd_protocol::SessionState::Live);
    assert!(f.notices().await.is_empty());
    // The same after a herdd restart (the row bound before the connection that answers):
    // the agent that leaves with no kind is still herd's, so the close goes on to its pane.
    let g = fx().await;
    g.fake.set_kind_lag(herdr_client::fake::KindLag {
        at_start: Duration::ZERO,
        at_exit: Duration::from_millis(500),
    });
    *g.access.since.lock().unwrap() = Some(now() + 60_000);
    let r = gate::type_exit(&g.exec, &g.session, "/exit", Duration::from_secs(3)).await;
    assert_eq!(r, Exit::Left);
    assert_eq!(g.row().await.state, herd_protocol::SessionState::Live);
    assert!(g.notices().await.is_empty());
    // herdr did list it with no kind meanwhile.
    let kindless = f
        .fake
        .exchanges()
        .iter()
        .filter(|x| x.request.method == "agent.get")
        .filter_map(|x| x.answer.clone())
        .filter(|a| {
            a.pointer("/result/agent/name") == Some(&serde_json::json!("demo-a"))
                && a.pointer("/result/agent/agent")
                    .is_none_or(serde_json::Value::is_null)
        })
        .count();
    assert!(kindless >= 2, "{kindless}");
    // Another agent in the terminal after the exit line, with no kind either: replaced, as
    // with a kind.
    let f = fx().await;
    f.fake.on_agent_prompt(PromptPlan::NoTurn);
    let real = f.agent_reply().await;
    let mut other = f.fake.client().agent_get(&f.pane).await.unwrap();
    other.name = Some("mine".into());
    other.agent = None;
    f.fake.script("agent.get", real.clone());
    f.fake.script("agent.get", real);
    f.fake.script(
        "agent.get",
        Reply::Result(serde_json::json!({"type": "agent_info", "agent": other})),
    );
    let r = gate::type_exit(&f.exec, &f.session, "/bye", Duration::from_millis(400)).await;
    assert!(
        matches!(&r, Exit::Replaced(w) if w.contains("another agent")),
        "{r:?}"
    );
    assert_eq!(f.row().await.state, herd_protocol::SessionState::Lost);
}

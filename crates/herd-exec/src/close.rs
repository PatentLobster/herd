//! `session.close` (harness.md section 3 "Closing"), and `close.done`, which closes a session
//! that is safe to close the same way, never with `force`.
//!
//! - Blocked (either source), `force`, a manifest without an exit line, or an untested
//!   version (`no_composer`): the pane is closed at once, `forced: true`.
//! - Otherwise the exit line through the gate ([`gate::type_exit`]): the agent leaves, then
//!   the leftover shell pane is closed (`forced: false`); still listed after
//!   `exit_timeout_ms`: the pane is closed, `forced: true`.
//! - Held before intent: stays `approved` and is retried on the next poll until it expires.
//!   Held after intent (the pane got busy between the precheck and typing): ends `failed`
//!   (`busy`) with nothing typed and nothing closed.
//! - No answer to the exit line: ends `unknown` with a notice; nothing else is done.
//!
//! - Before any herdr read, the intent's checks run read-only (pause, level, the act
//!   check): an approved command found again by a rescan reads nothing when its intent
//!   would not go ahead.
//!
//! Every `pane.close`, forced or not, first passes [`close_target`]: the row is still live,
//! bound by herd to an agent herd started (not restored, not unmanaged), its binding is
//! current ([`gate::binding_current`]), and herdr resolves the row's agent name to that
//! agent in the row's pane ([`gate::same_agent`]) or, when this call saw the agent leave or
//! the row was bound in this herdr lifetime, the pane holds no agent and the row's terminal.
//! The whole check must be answered within [`gate::FRESH`] right before the close, or it is
//! asked again. Otherwise the command ends `failed` (`stale_binding`)
//! with a notice and nothing is closed: pane ids are reused after a herdr restart, and the
//! pane may now be the owner's (I14). When herdr says the pane holds another terminal or
//! another agent while the binding is current, the row also ends `lost` with a notice
//! ([`gate::disown`]). The row ends `exited` only after herdr closed the
//! pane and no longer lists the agent (harness.md section 3: the end comes from herdr's
//! lifecycle).
//!
//! The exit line goes only to the agent herdr shows in the row's own terminal, and every check
//! after it takes that terminal's agent for herd's while it leaves (listed with no kind,
//! [`gate::same_agent`]), also after a herdd restart: herdr never gives a terminal id out
//! again. So a close that typed the exit line goes on to close the pane, unless another agent
//! took it meanwhile; it never leaves a shell behind on its own account.

use std::time::Duration;

use herd_protocol::kinds::{CloseDone, SessionClose};
use herd_protocol::{CommandKind, EventKind};
use herd_store::model::{Command, EventDraft, Outcome, Session, SessionEnd, SessionState, Subject};
use herd_store::{Intent, IntentCheck};
use herdr_client::{Client, ErrorCode};
use serde_json::{json, Map, Value};

use crate::check::intent_check;
use crate::gate::{self, Exit, InPane, Pre};
use crate::panes;
use crate::{ExecHandle, Ran};

/// How long herdr may take to stop listing the agent after `pane.close` answered.
const GONE_AFTER_CLOSE: Duration = Duration::from_secs(2);

pub(crate) enum Done {
    /// The pane is closed and herdr no longer lists the agent; `forced` as harness.md says.
    Closed {
        forced: bool,
    },
    Failed {
        reason: String,
        result: Option<Value>,
        notice: Option<String>,
    },
    Unknown(String),
}

impl Done {
    pub(crate) fn failed(reason: impl Into<String>) -> Done {
        Done::Failed {
            reason: reason.into(),
            result: None,
            notice: None,
        }
    }

    /// The pane is not (or may not be) this session's: nothing is closed.
    fn stale(sid: &str, why: String) -> Done {
        Done::Failed {
            reason: "stale_binding".into(),
            result: Some(json!({ "session": sid, "why": why })),
            notice: Some(format!(
                "session.close of {sid} closed nothing: {why}; look at the pane before closing \
                 it yourself"
            )),
        }
    }
}

/// Runs one approved `session.close`, or `close.done` (herd's own close of a session that is
/// safe to close, never with `force`). [`Ran::Held`]: held before intent, retry at the next
/// poll.
pub(crate) async fn run(h: &ExecHandle, cmd: Command, kind: CommandKind) -> Ran {
    let deps = &h.inner.deps;
    let id = cmd.id.clone();
    let params = match cmd.params.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let (sid, force) = if kind == CommandKind::CloseDone {
        match CloseDone::from_map(params.clone()) {
            Ok(p) => (p.session, false),
            Err(_) => return Ran::Ended,
        }
    } else {
        match SessionClose::from_map(params.clone()) {
            Ok(p) => (p.session, p.force),
            Err(_) => return Ran::Ended,
        }
    };
    // T4: one typing step per session at a time.
    let lock = h.session_lock(&sid);
    let _typing = lock.lock().await;
    let prepared = h.prepare(kind, &params, None).await;
    let profile = deps.profile.borrow().clone();
    let composer = deps.composer.clone();
    // The intent's checks first, read-only (pause, level, the act check): a command approved
    // before a pause, or persisted by an earlier run and found again by a rescan, reads
    // nothing from herdr when its intent would not go ahead now.
    let (cid, p2, prof2, comp2, prep2) = (
        id.clone(),
        params.clone(),
        profile.clone(),
        composer.clone(),
        prepared.clone(),
    );
    let would_go = deps
        .store
        .read(move |v| {
            // The store's own intent refuses any act while paused, the owner's web click
            // included; decide() alone lets that click through.
            if v.paused()? {
                return Ok(false);
            }
            Ok::<_, herd_store::Error>(match v.command(&cid)? {
                Some(c) => matches!(
                    intent_check(kind, v, &c, &p2, &prof2, &*comp2, &prep2),
                    IntentCheck::Go
                ),
                None => false,
            })
        })
        .await
        .unwrap_or(false);
    let s2 = sid.clone();
    let (session, blocked) = match deps
        .store
        .read(move |v| Ok::<_, herd_store::Error>((v.session(&s2)?, v.open_blocked(&s2)?)))
        .await
    {
        Ok((Some(s), b)) => (s, b.is_some()),
        _ => return Ran::Ended,
    };
    // A blocked session (either source) and force both close the pane at once.
    let mut forced = force || blocked;
    if would_go && !forced && session.state == SessionState::Live {
        match gate::precheck(h, &session).await {
            Pre::Ready { .. } => {}
            Pre::Held(_) => {
                // Stays approved; retried on each new poll until it expires (record_intent
                // expires it when its time passed).
                if cmd.expires_at.is_none_or(|at| at > h.now()) {
                    return Ran::Held;
                }
            }
            // No verified exit for this version: the pane close at once.
            Pre::Refused(_) => forced = true,
        }
    }
    let intent = deps
        .store
        .record_intent(id.clone(), move |tx, cmd| {
            // The act check and the full `decide()` again (data.md section 7), under the
            // one rule every act shares.
            Ok(intent_check(
                kind, tx, cmd, &params, &profile, &*composer, &prepared,
            ))
        })
        .await;
    let run = match intent {
        Ok(Intent::Started(run)) => run,
        _ => return Ran::Ended,
    };
    let work = close_work(h, &sid, forced);
    let done = tokio::select! {
        r = work => r,
        _ = h.cancelled() => { h.note_cancelled(&id); Done::Unknown("shutdown".into()) }
    };
    let s4 = sid.clone();
    let cid = id.clone();
    let unknown = matches!(done, Done::Unknown(_));
    let (oc, end, notice) = match done {
        Done::Closed { forced } => (
            Outcome::Done {
                result: Some(json!({ "session": sid, "forced": forced, "pane_closed": true })),
            },
            true,
            None,
        ),
        Done::Unknown(r) => {
            let notice = (r != "shutdown").then(|| {
                format!("{kind} {cid} ended unknown ({r}); it is never retried: look at the pane")
            });
            (Outcome::Unknown { reason: r }, false, notice)
        }
        Done::Failed {
            reason,
            result,
            notice,
        } => (Outcome::Failed { reason, result }, false, notice),
    };
    let _ = deps
        .store
        .finish_with(run, oc, move |tx, _| {
            if end {
                if let Some(s) = tx.session(&s4)? {
                    if s.state != SessionState::Exited {
                        tx.end_session(&s4, SessionEnd::Exited, "closed")?;
                    }
                }
            }
            if let Some(text) = notice {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .subject(Subject::session(&s4))
                        .field("kind", if unknown { "unknown" } else { "close" })
                        .field("text", text),
                )?;
            }
            Ok(())
        })
        .await;
    Ran::Ended
}

/// The work of a close after its intent: the exit line through the gate unless `forced`,
/// then [`close_target`] before any `pane.close`. The row is not ended here: the caller
/// ends it (`session.close`) or starts it again (`session.restart`).
pub(crate) async fn close_work(h: &ExecHandle, sid: &str, forced: bool) -> Done {
    let deps = &h.inner.deps;
    // The row again, after intent.
    let s3 = sid.to_string();
    let fresh = match deps.store.read(move |v| v.session(&s3)).await {
        Ok(Some(s)) => s,
        _ => return Done::failed("session_row"),
    };
    let Some(client) = deps.herdr.client() else {
        return Done::failed("herdr_unavailable");
    };
    if deps.herdr.readonly() {
        return Done::failed("herdr_readonly");
    }
    // The tab the pane leaves (a listing), shared evenly again once it is closed.
    let tab = panes::tab_of(&client, fresh.pane_id.as_deref()).await;
    let exit = deps
        .profile
        .borrow()
        .manifests
        .get(&fresh.harness)
        .and_then(|m| {
            m.session
                .exit
                .clone()
                .map(|e| (e.prompt, m.session.exit_timeout_ms))
        });
    let (forced, left) = match (forced, exit) {
        (true, _) | (false, None) => (true, false),
        (false, Some((text, timeout))) => {
            match gate::type_exit(h, &fresh, &text, Duration::from_millis(timeout)).await {
                Exit::Left => (false, true),
                Exit::StillListed => (true, false),
                Exit::Held(why) => {
                    return Done::Failed {
                        reason: "busy".into(),
                        result: Some(json!({ "session": sid, "why": why })),
                        notice: None,
                    }
                }
                Exit::Unknown(why) => return Done::Unknown(why),
                Exit::Replaced(why) => return Done::stale(sid, why),
            }
        }
    };
    // Before any pane.close: the pane is still this session's.
    match close_target(h, sid, left).await {
        Ok(Target::Pane(row, pane)) => {
            let done = close_pane(&client, sid, &row, &pane, forced).await;
            if let (Done::Closed { .. }, Some(t)) = (&done, &tab) {
                panes::rebalance(h, &client, t).await;
            }
            done
        }
        // The agent and its pane are both gone: nothing is left to close.
        Ok(Target::Gone) => Done::Closed { forced },
        Err(why) => Done::stale(sid, why),
    }
}

/// What [`close_target`] found.
enum Target {
    /// The pane to close, with the row read again.
    Pane(Box<Session>, String),
    /// The agent and the pane are both gone.
    Gone,
}

/// The check before every `pane.close`, on the row read again: it is `live`, herd started
/// the agent it is bound to ([`View::bound_by_herd`]: a role, and a binding that is not
/// restored) or holds it for its restart ([`View::held_for_restart`]), its binding is
/// current, and herdr says its pane holds the agent herd started or holds
/// ([`gate::same_agent`]: the row's terminal, name and kind). A pane with no agent is
/// accepted only when this call saw the agent leave (`left`) or the row was bound in the
/// herdr lifetime that answers, and only while the pane still holds the row's terminal: a
/// row bound earlier may name a pane id that herdr has since given to another pane, and a
/// pane closed and opened again within one lifetime gets a new terminal. A `starting` row
/// has no terminal and is never closed.
///
/// The whole check must be answered within [`gate::FRESH`], or it is asked again: the
/// `pane.close` that follows names a pane id, and a slow answer may describe the pane as it
/// was before herd's agent exited and another agent started in its shell.
async fn close_target(h: &ExecHandle, sid: &str, left: bool) -> Result<Target, String> {
    for _ in 0..gate::FRESH_TRIES {
        let t0 = std::time::Instant::now();
        let r = close_target_once(h, sid, left).await;
        if r.is_err() || t0.elapsed() <= gate::FRESH {
            return r;
        }
    }
    Err(format!(
        "herdr answered the check before pane.close more slowly than {} ms {} times",
        gate::FRESH.as_millis(),
        gate::FRESH_TRIES
    ))
}

/// One pass of [`close_target`]. herd's agent is looked up by its name (herdr resolves a
/// target by name first, so a lookup by pane id could answer with an agent of the owner's
/// named like that id), and must be in the row's pane with the row's terminal and kind. With
/// no agent by that name, the pane may be closed only when it holds no agent at all and
/// still the row's terminal.
async fn close_target_once(h: &ExecHandle, sid: &str, left: bool) -> Result<Target, String> {
    let deps = &h.inner.deps;
    let s = sid.to_string();
    let read = deps
        .store
        .read(move |v| {
            Ok::<_, herd_store::Error>((
                v.session(&s)?,
                v.bound_by_herd(&s)? || v.held_for_restart(&s)?,
            ))
        })
        .await;
    let (row, own) = match read {
        Ok((Some(r), own)) => (r, own),
        _ => return Err("the session row cannot be read".into()),
    };
    if row.state != SessionState::Live {
        return Err(format!("the session is {}", row.state));
    }
    // A restored agent herd holds for its restart (profile.md section 5, "Sandbox") is
    // closed as herd's own: the checks below still want the row's pane, terminal and name.
    if !own {
        return Err(
            "the session is bound to an agent herd did not start (restored or unmanaged)".into(),
        );
    }
    let (Some(pane), Some(terminal), Some(name)) = (
        row.pane_id.clone(),
        row.terminal_id.clone(),
        row.name.clone(),
    ) else {
        return Err("the session has no pane, no terminal or no agent name".into());
    };
    let Some(client) = deps.herdr.client() else {
        return Err("herdr is not connected".into());
    };
    if !gate::binding_current(deps, &row) {
        return Err(gate::NOT_CURRENT.into());
    }
    match client.agent_get(&name).await {
        Ok(a) => {
            if let Err(why) = gate::same_agent(deps, &row, &a) {
                gate::disown(deps, &row, &why).await;
                return Err(why);
            }
            Ok(Target::Pane(Box::new(row), pane))
        }
        Err(e) if e.is_not_found() => {
            if !(left || gate::bound_this_lifetime(deps, &row)) {
                return Err(format!(
                    "pane {pane} holds no agent named {name} and the session was bound before \
                     this herdr lifetime"
                ));
            }
            // herd's agent is gone. The pane may still hold another agent (one started in
            // herd's shell): only an empty pane is closed.
            match gate::agent_in_pane(&client, &pane, &terminal).await? {
                InPane::Empty => {}
                InPane::Agent(a) => {
                    let why = format!(
                        "pane {pane} holds another agent ({:?}, kind {:?}) than the one herd \
                         started",
                        a.name, a.agent
                    );
                    gate::disown(deps, &row, &why).await;
                    return Err(why);
                }
            }
            match client.pane_get(&pane).await {
                Ok(p) if p.terminal_id == terminal => Ok(Target::Pane(Box::new(row), pane)),
                Ok(p) => {
                    let why = format!(
                        "pane {pane} holds terminal {}, not the session's {terminal}",
                        p.terminal_id
                    );
                    gate::disown(deps, &row, &why).await;
                    Err(why)
                }
                Err(e) if e.is_not_found() => Ok(Target::Gone),
                Err(e) => Err(format!("pane.get: {e}")),
            }
        }
        Err(e) => Err(format!("agent.get: {e}")),
    }
}

/// `pane.close`, then herdr's answer decides: the session ends only when herdr no longer
/// lists its agent.
async fn close_pane(client: &Client, sid: &str, row: &Session, pane: &str, forced: bool) -> Done {
    match client.pane_close(pane).await {
        Ok(()) => {}
        // Already gone: what follows checks that the agent went with it.
        Err(e) if e.code() == Some(&ErrorCode::PaneNotFound) => {}
        Err(e) if e.is_outcome_unknown() => {
            return Done::Unknown(format!("pane.close: no answer ({e})"));
        }
        Err(e) => {
            let code = e.code().map(|c| c.to_string()).unwrap_or_default();
            return Done::Failed {
                reason: "pane_close".into(),
                result: Some(json!({ "session": sid, "herdr": code, "message": e.to_string() })),
                notice: Some(format!(
                    "session.close of {sid}: herdr refused pane.close ({e}); the session is \
                     unchanged"
                )),
            };
        }
    }
    let deadline = tokio::time::Instant::now() + GONE_AFTER_CLOSE;
    let name = row.name.clone().unwrap_or_default();
    loop {
        match client.agent_get(&name).await {
            Err(e) if e.is_not_found() => return Done::Closed { forced },
            // An agent by that name elsewhere, or with another terminal, is not this
            // session's agent: herd's agent went with the pane herdr just closed.
            Ok(a) if a.pane_id != pane || row.terminal_id.as_deref() != Some(&a.terminal_id) => {
                return Done::Closed { forced }
            }
            _ => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return Done::Failed {
                reason: "pane_close".into(),
                result: Some(json!({ "session": sid, "why": "the agent is still listed" })),
                notice: Some(format!(
                    "session.close of {sid}: herdr answered pane.close but still lists the \
                     agent; the session is unchanged"
                )),
            };
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

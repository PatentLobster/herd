//! Restored sessions wait for their restart (profile.md section 5, "Sandbox"; data.md
//! section 5).
//!
//! When herdr restarts, it brings each agent back with its resume command and none of herd's
//! flags: no sandbox settings for Claude Code, no srt launcher for Codex, Pi or Cursor. herd
//! binds such an agent again as `restored` and never types into it, but the agent itself runs
//! outside its sandbox. So for a session whose restart would run in a sandbox (it started in
//! one and the owner hasn't taken it over since, or its item's lane is dim or dark now and
//! keeps its sandbox on), herd holds the session as a take-over does
//! ([`Tx::hold_restored`]): herd types nothing into it, parks every act on it, and no lane's
//! switch reaches it. Only `session.restart` passes the hold. It closes the pane without
//! typing and starts the session again with herd's argv, sandbox included, and the hold ends
//! there.
//!
//! herd files that restart itself, as herdd, once per hold, while the session rests (or is
//! lost) and herdr is settled. `decide()` gives it the level the lane's switch allows, within
//! `[caps]`, and pause holds it. None while a breaker or its budget holds the item.
//!
//! A Lit session that started without a sandbox keeps the notice only. herd holds each
//! restored agent once, so after the owner hands one back herd leaves it alone. A session herd
//! holds that herd bound itself again (started some other way than the restart) is handed
//! back by herd.
//!
//! [`Tx::hold_restored`]: herd_store::Tx::hold_restored

use std::sync::Arc;

use herd_profile::ActiveProfile;
use herd_protocol::types::CmdSubmitParams;
use herd_protocol::{ActorKind, Channel, CommandKind, GuardMode, Ms, SessionState};
use herd_store::model::{CommandFilter, Origin, SessionFilter};
use herd_store::View;
use serde_json::{json, Map};

use crate::lanes::Lanes;
use crate::state::Shared;
use crate::wire::Caller;

/// What one look at the store finds to do.
#[derive(Debug, Default, PartialEq)]
struct Due {
    /// Restored agents to hold: the session, the agent's terminal and why.
    hold: Vec<(String, String, String)>,
    /// Sessions herd holds whose restart herd files now.
    restart: Vec<String>,
    /// Sessions herd holds that herd bound itself again: herd hands them back.
    release: Vec<String>,
}

/// What one look at the store finds. `filing`: herd may file restarts now (herdr is settled).
fn due(v: &View<'_>, profile: &ActiveProfile, now: Ms, filing: bool) -> herd_store::Result<Due> {
    let mut out = Due::default();
    let sessions = v.sessions(&SessionFilter {
        states: vec![SessionState::Live, SessionState::Lost],
        ..SessionFilter::default()
    })?;
    if sessions.iter().all(|s| s.role.is_none()) {
        return Ok(out);
    }
    let lanes = Lanes::read(profile, v, now)?;
    let parked = crate::breakers::parked(v)?;
    for s in sessions.iter().filter(|s| s.role.is_some()) {
        // A guard that cannot be read counts as held: herd leaves the session alone.
        let Ok(guard) = v.guard(&s.id) else {
            continue;
        };
        let held = guard.as_ref().filter(|g| g.mode == GuardMode::Held);
        if let Some(g) = held.filter(|g| g.by.kind == ActorKind::Herdd) {
            if s.state == SessionState::Live && v.bound_by_herd(&s.id)? {
                out.release.push(s.id.clone());
                continue;
            }
            let resting = s.state == SessionState::Lost || s.status.is_resting();
            let breaker = s.item_id.as_ref().is_some_and(|i| parked.contains(i));
            let filed = v
                .commands(&CommandFilter::of_session(
                    &s.id,
                    CommandKind::SessionRestart,
                ))?
                .iter()
                .any(|c| c.created_at >= g.since);
            if filing && resting && !breaker && !filed {
                out.restart.push(s.id.clone());
            }
            continue;
        }
        // The owner holds it: nothing of herd's reaches it anyway.
        if held.is_some() || s.state != SessionState::Live {
            continue;
        }
        let Some(terminal) = s.terminal_id.clone() else {
            continue;
        };
        if !v.restored_agent(&s.id)? || v.held_agent(&s.id, &terminal)? {
            continue;
        }
        let item = match &s.item_id {
            Some(i) => v.item(i)?,
            None => None,
        };
        // Its restart runs confined (herd-exec's `confinement`): it keeps the sandbox its
        // last start ran in until the owner takes it over, and otherwise gets the one its
        // lane gives while dim or dark, unless the lane turned it off.
        let kept = match v.start_sandbox(&s.id)? {
            Some(sb) => !v.taken_over_since(&s.id, sb.began)?,
            None => false,
        };
        let lane = item
            .as_ref()
            .and_then(|i| lanes.switched(i))
            .filter(|(name, _)| lanes.lane_named(name).is_none_or(|l| l.sandbox));
        let why = match (kept, lane) {
            (true, _) => "the sandbox it started in".to_string(),
            (false, Some((lane, light))) => {
                format!("the sandbox a start in lane {lane} ({light}) gets")
            }
            (false, None) => continue,
        };
        out.hold.push((
            s.id.clone(),
            terminal,
            format!(
                "herdr restored it without herd's flags, outside {why}; herd types nothing \
                 into it until session.restart starts it again"
            ),
        ));
    }
    Ok(out)
}

fn herdd() -> Caller {
    Caller {
        actor: ActorKind::Herdd,
        channel: Channel::Internal,
        session: None,
        ctx_mismatch: false,
        rule: None,
        cause: None,
        pane: None,
    }
}

/// One pass: hold the restored agents that need it, hand back the ones herd bound itself
/// again, and file the restarts of the ones herd holds.
pub(crate) async fn pass(shared: &Arc<Shared>, profile: &ActiveProfile) {
    let now = shared.now();
    let filing = shared.observer().is_some_and(|o| o.settled());
    let p = profile.clone();
    let Ok(found) = shared.store.read(move |v| due(v, &p, now, filing)).await else {
        return;
    };
    for (sid, terminal, reason) in found.hold {
        let _ = shared
            .store
            .write(Origin::herdd(), move |tx| {
                // Read again: the agent is still the restored one, and nobody holds it.
                let same = tx.session(&sid)?.is_some_and(|s| {
                    s.state == SessionState::Live && s.terminal_id.as_deref() == Some(&terminal)
                });
                if !same
                    || tx.guard(&sid)?.is_some_and(|g| g.mode == GuardMode::Held)
                    || !tx.restored_agent(&sid)?
                    || tx.held_agent(&sid, &terminal)?
                {
                    return Ok(());
                }
                tx.hold_restored(&sid, &terminal, &reason).map(drop)
            })
            .await;
    }
    for sid in found.release {
        let _ = shared
            .store
            .write(Origin::herdd(), move |tx| {
                let herds = tx
                    .guard(&sid)?
                    .is_some_and(|g| g.mode == GuardMode::Held && g.by.kind == ActorKind::Herdd);
                if herds && tx.bound_by_herd(&sid)? {
                    tx.hand_back(&sid, None)?;
                }
                Ok::<_, herd_store::Error>(())
            })
            .await;
    }
    for sid in found.restart {
        let mut params = Map::new();
        params.insert("session".into(), json!(sid));
        let p = CmdSubmitParams {
            id: shared.new_command_id(),
            kind: CommandKind::SessionRestart.as_str().to_string(),
            params,
            expires_at: None,
            wait_ms: None,
            dry_run: false,
        };
        let _ = crate::submit::submit(shared, &herdd(), p, None).await;
    }
}

//! herd closes finished sessions and removes their worktrees (profile.md section 3,
//! "`[cleanup]`"). Off until the approved `policy.toml` has a `[cleanup]` table.
//!
//! Two stages, each re-run from the store on every pass, so a pass that herdd's restart cut
//! short is finished by the next one:
//!
//! 1. `close.done` for each session that is safe to close by the board's own rule
//!    ([`herd_store::View::safe_to_close`]), once: a `close.done` of the session filed at
//!    any time counts, whatever became of it. Only while herdr is settled, so the rows are
//!    true to it.
//! 2. `worktree.remove` for the worktree of each session a `close.done` closed, once. The
//!    act check asks `wt` about the worktree and refuses what must stay. A refusal that waits
//!    for the owner (dirty, a commit after the merge, unpushed, not merged) is stored and gets
//!    one notice; one that passes by itself (a session or a process still in it, an open pull
//!    request, a fact `wt` couldn't read) is not stored, and the next pass asks again. Each
//!    reason a worktree is kept for gets one notice, the first time (a counter in the store
//!    remembers it), so the owner knows why it stays.
//!
//! Each pass also has the executor drop the rescues of removed worktrees older than
//! `[cleanup] rescue_days` ([`crate::ExecutorPort::prune_rescues`]).
//!
//! Neither stage files anything for a session the owner holds, for the item of a breaker, or
//! while its kind is `off` in the approved `policy.toml`. Both are filed as herdd through the
//! normal submit path, so `decide()` gives each its level, and a card waits as long as any
//! suggestion of a rule (`[watch].suggestion_ttl_h`).

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use herd_profile::ActiveProfile;
use herd_protocol::types::CmdSubmitParams;
use herd_protocol::{
    ActorKind, Channel, CommandKind, CommandStatus, GuardMode, Level, SessionState,
};
use herd_store::model::{CommandFilter, SessionFilter, Subject};
use herd_store::View;
use serde_json::{json, Map};

use crate::state::Shared;
use crate::wire::Caller;

/// What one look at the store finds to file.
#[derive(Debug, Default, PartialEq)]
struct Due {
    /// Sessions to file `close.done` for.
    close: Vec<String>,
    /// Sessions whose worktree to file `worktree.remove` for, with that worktree.
    remove: Vec<(String, String)>,
}

/// Which stages a pass runs: a kind `off` in the approved policy is filed by neither.
#[derive(Clone, Copy, Debug)]
struct Stages {
    close: bool,
    remove: bool,
}

fn held(v: &View<'_>, sid: &str) -> bool {
    // A guard that cannot be read counts as held: herd leaves the session alone.
    v.guard(sid)
        .map_or(true, |g| g.is_some_and(|g| g.mode == GuardMode::Held))
}

fn due(v: &View<'_>, stages: Stages) -> herd_store::Result<Due> {
    let mut out = Due::default();
    let parked = crate::breakers::parked(v)?;
    let breaker = |item: &Option<String>| item.as_ref().is_some_and(|i| parked.contains(i));
    if stages.close {
        for s in v.sessions(&SessionFilter {
            states: vec![SessionState::Live],
            ..SessionFilter::default()
        })? {
            // Never a row bound to an agent herd did not start (restored): herd closes only
            // what it started.
            if !v.safe_to_close(&s)?
                || breaker(&s.item_id)
                || held(v, &s.id)
                || !v.bound_by_herd(&s.id)?
            {
                continue;
            }
            if v.commands(&CommandFilter::of_session(&s.id, CommandKind::CloseDone))?
                .is_empty()
            {
                out.close.push(s.id);
            }
        }
    }
    if stages.remove {
        let mut paths = HashSet::new();
        for s in v.sessions(&SessionFilter {
            states: vec![SessionState::Exited],
            ..SessionFilter::default()
        })? {
            let Some(path) = s.worktree.clone() else {
                continue;
            };
            if s.role.is_none() || breaker(&s.item_id) || held(v, &s.id) {
                continue;
            }
            let cmds = v.commands(&CommandFilter {
                session: Some(s.id.clone()),
                ..CommandFilter::default()
            })?;
            let closed = cmds.iter().any(|c| {
                c.kind == CommandKind::CloseDone.as_str() && c.status == CommandStatus::Done
            });
            let filed = cmds
                .iter()
                .any(|c| c.kind == CommandKind::WorktreeRemove.as_str());
            // One worktree, one removal in a pass: a worker and its reviewer may share it.
            if closed && !filed && paths.insert(path.clone()) {
                out.remove.push((s.id, path));
            }
        }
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

/// What a refusal that waits for the owner says, by its reason.
fn kept(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "dirty" => "it has changes that aren't committed",
        "after_merge" => {
            "its branch has a commit after the head of its merged pull request, made after the \
             merge"
        }
        "unpushed" => "its branch has commits that aren't pushed",
        "not_merged" => "its branch isn't merged",
        _ => return None,
    })
}

/// Runs the stages every `Timings::cleanup_scan` while herdd runs.
pub(crate) async fn run(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(shared.timings.cleanup_scan).await;
        if shared.stopping.load(Ordering::SeqCst) {
            return;
        }
        let profile = shared.profile();
        pass(&shared, &profile).await;
    }
}

/// One pass of both stages.
async fn pass(shared: &Arc<Shared>, profile: &ActiveProfile) {
    let Some(policy) = profile.policy.as_ref().filter(|_| profile.acked) else {
        return;
    };
    let Some(cfg) = policy.cleanup else {
        return;
    };
    let Some(exec) = shared.executor() else {
        return;
    };
    exec.prune_rescues(cfg.rescue_days).await;
    let on = |k: CommandKind| policy.levels.get(&k) != Some(&Level::Off);
    let stages = Stages {
        // The rows are true to herdr only once it is settled.
        close: on(CommandKind::CloseDone) && shared.observer().is_some_and(|o| o.settled()),
        remove: on(CommandKind::WorktreeRemove),
    };
    let Ok(found) = shared.store.read(move |v| due(v, stages)).await else {
        return;
    };
    let ttl_h = profile
        .profile
        .as_ref()
        .map(|p| p.watch.suggestion_ttl_h)
        .unwrap_or(8);
    let file = |kind: CommandKind, sid: &str| {
        let mut params = Map::new();
        params.insert("session".into(), json!(sid));
        CmdSubmitParams {
            id: shared.new_command_id(),
            kind: kind.as_str().to_string(),
            params,
            expires_at: Some(herd_protocol::format_ms(
                shared.now() + i64::from(ttl_h) * 3_600_000,
            )),
            wait_ms: None,
            dry_run: false,
        }
    };
    for sid in found.close {
        let p = file(CommandKind::CloseDone, &sid);
        let _ = crate::submit::submit(shared, &herdd(), p, None).await;
    }
    for (sid, path) in found.remove {
        let p = file(CommandKind::WorktreeRemove, &sid);
        let (reason, text) = match crate::submit::submit(shared, &herdd(), p, None).await {
            // Stored refused for a reason that waits for the owner.
            Ok(stored) => {
                let c = &stored["command"];
                let reason = c["reason"].as_str().unwrap_or("").to_string();
                let Some(why) = (c["status"] == "refused").then(|| kept(&reason)).flatten() else {
                    continue;
                };
                (
                    reason,
                    format!(
                        "herd keeps the worktree {path} of session {sid}: {why}. Remove it \
                         yourself with wt rm when you are done with it"
                    ),
                )
            }
            // Refused for a reason that passes by itself: herd asks again at the next pass.
            Err(e) => {
                let Some(reason) = e.detail.get("reason").and_then(|r| r.as_str()) else {
                    continue;
                };
                (
                    reason.to_string(),
                    format!(
                        "{} (session {sid}). That passes by itself: herd looks again at every \
                         pass and removes the worktree once nothing keeps it",
                        e.message
                    ),
                )
            }
        };
        once(shared, &format!("cleanup-keep:{path}:{reason}"), &sid, text).await;
    }
}

/// A `cleanup` notice raised once ever for `key`: the store counts it in the same
/// transaction, so a restart doesn't raise it again.
async fn once(shared: &Shared, key: &str, sid: &str, text: String) {
    let (key, sid) = (key.to_string(), sid.to_string());
    let _ = shared
        .store
        .write(herd_store::model::Origin::herdd(), move |tx| {
            if tx.counter_latest(&key)?.is_some() {
                return Ok(());
            }
            let now = tx.now();
            tx.count(&key, now)?;
            tx.append_event(
                herd_store::model::EventDraft::new(herd_protocol::EventKind::NoticeRaised)
                    .subject(Subject::session(&sid))
                    .field("kind", "cleanup")
                    .field("text", text),
            )
            .map(drop)
        })
        .await;
}

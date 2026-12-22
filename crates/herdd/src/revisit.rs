//! After a hand back (wire.md section 8, "Take over and hand back"): herd looks again at each
//! act of its own that it parked while the owner held the session, and decides it anew under
//! the policy of now. Nothing parked runs as it was.
//!
//! - Only herd's own acts (actor `herdd`): its nudges, wakes and closes. herdd counted each as
//!   filed and never files it again, so without this second look nothing would. Anyone
//!   else's parked act was answered `held` where its sender sees it, and stays as it ended.
//! - Only after a hold of the owner's. When herd held the session itself, because herdr
//!   restored it outside herd's flags, what it parked stays dropped.
//! - With a note, herd waits until the note's `pane.reply` has ended, so the note stays the
//!   session's next message. Once the note is typed, the session has a new turn: a stuck
//!   stretch (`session.idle_stuck`) of the session that opened before it is over, though herd
//!   closes the incident only when it sees that turn finish.
//! - A stale act is withdrawn with a reason, and nothing is filed: its item is done or
//!   closed, or the incident it answered has closed, because the pull request's head moved
//!   (`head_moved`) or because what it answered is over (`incident_closed`). The same act
//!   parked twice is filed again once (`duplicate`).
//! - Every other act is filed again as a new command, from herd, with the parked one as its
//!   `cause`, as the approved `[hand_back] parked` says (profile.md section 3):
//!   - `cards` (the default): through the act check and `decide()` like any act, except that
//!     one `decide()` would run by itself waits at `click` for the owner instead
//!     ([`crate::submit::AT_CLICK`]). Nothing is typed after the note by itself.
//!   - `type`: through the act check and `decide()` like any act, so it may run, wait for the
//!     owner, be refused, or be turned away by the act check (withdrawn with the check's
//!     reason). Right before it acts herd checks it once more.
//!   - `drop`: nothing is filed. Each is listed as withdrawn (`dropped`), at once, without
//!     waiting for the note: the note is all the session gets.
//!
//! What came of each is the hand back's `result.again`, in the order herd parked them, and
//! the setting it ran under is `result.parked_acts`.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use herd_profile::files::HandBackParked;
use herd_protocol::types::CmdSubmitParams;
use herd_protocol::{ActorKind, Channel, FactSource, ItemState};
use herd_store::model::{Command, Origin};
use herd_store::View;
use serde_json::{json, Map, Value};

use crate::state::Shared;
use crate::wire::Caller;

/// What herd does with one parked act before it files anything: file it again, or withdraw
/// it with a reason and a line for a person.
#[derive(Debug, PartialEq, Eq)]
enum Look {
    Again,
    Withdrawn(&'static str, String),
}

/// Looks again, in the background, at the acts the hand back `back` of `session` dropped
/// (oldest first), once the note's `pane.reply` (`reply`) has ended, and stores what came of
/// each as the hand back's `result.again`.
pub(crate) fn after_hand_back(
    shared: &Arc<Shared>,
    back: String,
    dropped: Vec<String>,
    reply: Option<String>,
) {
    if dropped.is_empty() {
        return;
    }
    let mode = shared
        .profile()
        .policy
        .as_ref()
        .map(|p| p.hand_back.parked)
        .unwrap_or_default();
    let shared = shared.clone();
    tokio::spawn(async move {
        if let (Some(r), false) = (&reply, mode == HandBackParked::Drop) {
            if !reply_ended(&shared, r).await {
                return;
            }
        }
        let again = look_again(&shared, &dropped, reply, mode).await;
        let _ = shared
            .store
            .write(Origin::herdd(), move |tx| {
                let mut r = tx
                    .command(&back)?
                    .and_then(|c| c.result.map(|r| r.to_value()))
                    .unwrap_or_else(|| json!({}));
                r["again"] = Value::Array(again);
                r["parked_acts"] = json!(mode.as_str());
                tx.set_command_result(&back, &r)
            })
            .await;
    });
}

/// Waits until the note's reply has ended (or is gone). False when herdd stops first.
async fn reply_ended(shared: &Arc<Shared>, reply: &str) -> bool {
    loop {
        if shared.stopping.load(Ordering::SeqCst) {
            return false;
        }
        let id = reply.to_string();
        let ended = shared
            .store
            .read(move |v| v.command(&id))
            .await
            .map(|c| c.is_none_or(|c| c.status.is_terminal()))
            .unwrap_or(false);
        if ended {
            return true;
        }
        tokio::time::sleep(shared.timings.rules_tick).await;
    }
}

/// herd's own caller, with `cause` the parked act a new command is filed in place of.
fn herdd(cause: &str) -> Caller {
    Caller {
        actor: ActorKind::Herdd,
        channel: Channel::Internal,
        session: None,
        ctx_mismatch: false,
        rule: None,
        cause: Some(cause.to_string()),
        pane: None,
    }
}

async fn look_again(
    shared: &Arc<Shared>,
    dropped: &[String],
    reply: Option<String>,
    mode: HandBackParked,
) -> Vec<Value> {
    let ids = dropped.to_vec();
    let rows: Vec<(Command, Look)> = shared
        .store
        .read(move |v| {
            // When the owner's note was typed into the session, if it was.
            let typed = match &reply {
                Some(r) => v
                    .command(r)?
                    .filter(|c| c.status == herd_protocol::CommandStatus::Done)
                    .and_then(|c| c.finished_at.or(c.started_at)),
                None => None,
            };
            let mut out: Vec<(Command, Look)> = Vec::new();
            for id in &ids {
                let Some(c) = v.command(id)? else { continue };
                if c.actor_kind != ActorKind::Herdd.as_str() {
                    continue;
                }
                let twin = out.iter().any(|(o, look)| {
                    *look == Look::Again && o.kind == c.kind && o.params == c.params
                });
                let look = match twin {
                    _ if mode == HandBackParked::Drop => Look::Withdrawn(
                        "dropped",
                        "[hand_back] parked = \"drop\": herd files nothing it parked again, and \
                         your note is all the session gets"
                            .into(),
                    ),
                    true => Look::Withdrawn(
                        "duplicate",
                        "herd parked the same act before, and files it again once".into(),
                    ),
                    false => stale(v, &c, typed)?.unwrap_or(Look::Again),
                };
                out.push((c, look));
            }
            Ok::<_, herd_store::Error>(out)
        })
        .await
        .unwrap_or_default();
    let mut again = Vec::new();
    for (c, look) in rows {
        let mut entry = json!({"parked": c.id, "kind": c.kind});
        match look {
            Look::Withdrawn(reason, why) => {
                entry["withdrawn"] = json!(reason);
                entry["why"] = json!(why);
            }
            Look::Again => {
                let params = match c.params.to_value() {
                    Value::Object(m) => m,
                    _ => Map::new(),
                };
                let p = CmdSubmitParams {
                    id: shared.new_command_id(),
                    kind: c.kind.clone(),
                    params,
                    expires_at: None,
                    wait_ms: None,
                    dry_run: false,
                };
                let caller = herdd(&c.id);
                let filed = crate::submit::submit(shared, &caller, p, None);
                let filed = match mode {
                    HandBackParked::Cards => crate::submit::AT_CLICK.scope(true, filed).await,
                    _ => filed.await,
                };
                match filed {
                    Ok(v) => {
                        entry["command"] = v["command"]["id"].clone();
                        entry["status"] = v["command"]["status"].clone();
                    }
                    Err(e) => {
                        let reason = e
                            .detail
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or(e.code.as_str())
                            .to_string();
                        entry["withdrawn"] = json!(reason);
                        entry["why"] = json!(e.message);
                    }
                }
            }
        }
        again.push(entry);
    }
    again
}

/// Why a parked act is stale now, when it is: its item is done or closed, or the incident it
/// answered has closed. `typed`: when the hand back's note was typed into the session; a stuck
/// stretch that opened before it is over, as the note gave the session a new turn.
fn stale(
    v: &View<'_>,
    c: &Command,
    typed: Option<herd_protocol::Ms>,
) -> herd_store::Result<Option<Look>> {
    if let Some(item) = c
        .item_id
        .as_deref()
        .map(|i| v.item(i))
        .transpose()?
        .flatten()
    {
        match item.state {
            ItemState::Done => {
                return Ok(Some(Look::Withdrawn(
                    "item_done",
                    format!("its item {} is done", item.id),
                )))
            }
            ItemState::Closed => {
                return Ok(Some(Look::Withdrawn(
                    "item_closed",
                    format!("its item {} is closed", item.id),
                )))
            }
            _ => {}
        }
    }
    let Some(id) = c.params.to_value()["incident"].as_i64() else {
        return Ok(None);
    };
    let Some(inc) = v.incident(id)? else {
        return Ok(Some(Look::Withdrawn(
            "incident_closed",
            format!("herd no longer has incident {id}"),
        )));
    };
    if inc.closed_at.is_none() {
        // herd closes a stuck stretch when it sees a turn finish; the note's turn has only
        // started, and a nudge typed now would follow the owner's note.
        let noted = inc.kind == herd_protocol::IncidentKind::SessionIdleStuck.as_str()
            && inc.session_id.is_some()
            && inc.session_id == c.session_id
            && typed.is_some_and(|t| t >= inc.opened_at);
        return Ok(noted.then(|| {
            Look::Withdrawn(
                "incident_closed",
                format!(
                    "{} {id} is over: the owner's note gave the session a new turn",
                    inc.kind
                ),
            )
        }));
    }
    // A forge incident is about one head of the pull request (`<head>:<comment>` for
    // `pr.threads`): a newer head closed it.
    let was = inc.head.split(':').next().unwrap_or_default();
    let head = match (&inc.item_id, inc.kind.starts_with("pr.")) {
        (Some(item), true) => match v.item(item)? {
            Some(i) => match (i.repo.as_deref(), i.pr_number) {
                (Some(repo), Some(n)) => v
                    .fact(FactSource::Forge, &format!("pr:{repo}#{n}"))?
                    .map(|f| f.head),
                _ => None,
            },
            None => None,
        },
        _ => None,
    };
    Ok(Some(match head {
        Some(now) if !now.is_empty() && !was.is_empty() && now != was => Look::Withdrawn(
            "head_moved",
            format!(
                "the pull request's head moved from {} to {} since {} opened",
                short(was),
                short(&now),
                inc.kind
            ),
        ),
        _ => Look::Withdrawn(
            "incident_closed",
            format!("{} {id} closed: what it answered is over", inc.kind),
        ),
    }))
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

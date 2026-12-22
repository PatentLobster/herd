//! herd starts a reviewer when a pull request is ready (profile.md section 3, "`[reviews]`").
//!
//! While the approved `policy.toml` has a `[reviews]` table and `review.start` is not `off`,
//! herdd files `review.start`, as herdd, for each `ready` item whose ready gate passed a head
//! that has no verdict yet ([`View::review_head`]). Once per head: a `review.start` of the item
//! for that head counts, whatever became of it. None while herd is paused, while herdr is not
//! settled or another herd acts on it, while a reviewer of the item is at work, or while a
//! breaker or its budget holds the item. `decide()` gives it its level.
//!
//! Each head herd started a reviewer for is one round: a `review.start` that was approved, runs
//! or ended `done` or `unknown`. Once an item has had `[reviews] rounds` of them, herd files
//! none for its next head and raises one notice for that head instead, counted in
//! `review-cap:<item>:<sha>`. One herd filed that was refused for good also gets a notice.
//!
//! A card that waits for the owner is withdrawn once its head is not due any more (`not_due`:
//! the item left `ready`, its head moved, or a verdict for that head came), and when herd
//! starts no reviewer any more (`reviews_off`).
//!
//! [`View::review_head`]: herd_store::View::review_head

use std::collections::BTreeSet;
use std::sync::Arc;

use herd_profile::ActiveProfile;
use herd_protocol::kinds::verdict_counts;
use herd_protocol::types::CmdSubmitParams;
use herd_protocol::{ActorKind, Channel, CommandKind, CommandStatus, EventKind, ItemState, Level};
use herd_store::model::{CommandFilter, EventDraft, ItemFilter, Origin, Subject};
use herd_store::View;
use serde_json::{json, Map};

use crate::state::Shared;
use crate::wire::Caller;

/// The statuses of a `review.start` that used a round: herd started, or is starting, its
/// reviewer.
const ROUND: [CommandStatus; 4] = [
    CommandStatus::Approved,
    CommandStatus::Running,
    CommandStatus::Done,
    CommandStatus::Unknown,
];

/// What one look at the store finds to do.
#[derive(Debug, Default, PartialEq)]
struct Due {
    /// Heads to file a `review.start` for: the item and the head.
    file: Vec<(String, String)>,
    /// Items past their rounds, with a head no notice was raised for yet: the item, the
    /// head, the rounds it had and `repo#pr`.
    capped: Vec<(String, String, usize, String)>,
    /// Waiting cards to withdraw: the command, the reason (`reviews_off`, or `not_due` when
    /// their head is not due any more) and why.
    withdraw: Vec<(String, &'static str, String)>,
}

fn cap_counter(item: &str, sha: &str) -> String {
    format!("review-cap:{item}:{sha}")
}

fn short(sha: &str) -> &str {
    &sha[..7.min(sha.len())]
}

/// What one look at the store finds. `rounds`: the approved `[reviews] rounds`, `None` while
/// herd starts no reviewer. `filing`: herdr is settled and this herd acts on it, so herd may
/// file now unless it is paused.
fn due(v: &View<'_>, rounds: Option<u32>, filing: bool) -> herd_store::Result<Due> {
    let mut out = Due::default();
    let filing = filing && !v.paused().unwrap_or(true);
    for c in v.commands(&CommandFilter {
        kind: Some(CommandKind::ReviewStart),
        statuses: vec![CommandStatus::Suggested],
        ..CommandFilter::default()
    })? {
        if rounds.is_none() {
            let why = "herd starts no reviewer: the approved policy.toml has no [reviews] \
                       table, or review.start is off";
            out.withdraw
                .push((c.id.clone(), "reviews_off", why.to_string()));
            continue;
        }
        let sha = c.params.to_value()["sha"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let item = match c.item_id.as_deref() {
            Some(i) => v.item(i)?,
            None => None,
        };
        let why = match item.as_ref().map(|i| v.review_head(i)).transpose()? {
            Some(Ok(head)) if verdict_counts(&sha, Some(&head)) => continue,
            Some(Ok(head)) => format!("the ready gate passed {} since", short(&head)),
            Some(Err(wait)) => wait.why,
            None => "the item is gone".to_string(),
        };
        out.withdraw.push((c.id.clone(), "not_due", why));
    }
    let Some(rounds) = rounds else {
        return Ok(out);
    };
    let parked = crate::breakers::parked(v)?;
    for item in v.items(&ItemFilter {
        plan: None,
        states: vec![ItemState::Ready],
    })? {
        if parked.contains(&item.id) {
            continue;
        }
        let Ok(sha) = v.review_head(&item)? else {
            continue;
        };
        let starts = v.commands(&CommandFilter {
            item: Some(item.id.clone()),
            kind: Some(CommandKind::ReviewStart),
            ..CommandFilter::default()
        })?;
        let sha_of = |c: &herd_store::model::Command| {
            c.params.to_value()["sha"]
                .as_str()
                .map(str::to_ascii_lowercase)
        };
        if starts
            .iter()
            .any(|c| sha_of(c).is_some_and(|s| verdict_counts(&s, Some(&sha))))
        {
            continue;
        }
        let used: BTreeSet<String> = starts
            .iter()
            .filter(|c| ROUND.contains(&c.status))
            .filter_map(sha_of)
            .collect();
        if used.len() >= rounds as usize {
            if v.counter(&cap_counter(&item.id, &sha), 0)? == 0 {
                let pr = format!(
                    "{}#{}",
                    item.repo.as_deref().unwrap_or_default(),
                    item.pr_number.unwrap_or_default()
                );
                out.capped.push((item.id.clone(), sha, used.len(), pr));
            }
            continue;
        }
        if filing && v.reviewer_at_work(&item.id)?.is_none() {
            out.file.push((item.id.clone(), sha));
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

/// Raises a notice about an item's review, kind `review`, about the head `sha`; `capped`: past
/// `[reviews] rounds`, so the board offers to start a reviewer. With `once`, only if that
/// counter is still 0, and counts it.
async fn notice(
    shared: &Arc<Shared>,
    item: String,
    text: String,
    sha: String,
    capped: bool,
    once: Option<String>,
) {
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| {
            if let Some(key) = &once {
                if tx.counter(key, 0)? > 0 {
                    return Ok(());
                }
                tx.count(key, 0)?;
            }
            tx.append_event(
                EventDraft::new(EventKind::NoticeRaised)
                    .subject(Subject {
                        plan: item.split_once('/').map(|(plan, _)| plan.to_string()),
                        item: Some(item),
                        session: None,
                    })
                    .field("kind", "review")
                    .field("text", text)
                    .field("sha", sha)
                    .field("capped", capped),
            )
            .map(drop)
        })
        .await;
}

/// One pass: withdraw the cards whose head is not due any more, file the heads that are, and
/// tell the owner about the items past their rounds.
pub(crate) async fn pass(shared: &Arc<Shared>, profile: &ActiveProfile) {
    let policy = profile.policy.clone().unwrap_or_default();
    let rounds = policy
        .reviews
        .filter(|_| policy.levels.get(&CommandKind::ReviewStart) != Some(&Level::Off))
        .map(|r| r.rounds);
    // As for `dispatch.next`: nothing while another herd acts on this herdr.
    let filing = shared.observer().is_some_and(|o| o.settled())
        && !matches!(
            shared.herdr_view(),
            crate::HerdrView::Connected { readonly: true }
        );
    let Ok(found) = shared.store.read(move |v| due(v, rounds, filing)).await else {
        return;
    };
    for (id, reason, why) in found.withdraw {
        let _ = shared
            .store
            .write(Origin::herdd(), move |tx| {
                tx.withdraw_command(&id, reason, &why)
            })
            .await;
    }
    for (item, sha, had, pr) in found.capped {
        let text = format!(
            "item {item} has had {had} review rounds, as many as [reviews] rounds allows, so herd \
             starts no reviewer for {}. Review it yourself, or start one (Start a reviewer on the board, or herd pr-session {})",
            short(&sha),
            pr.replace('#', " ")
        );
        let key = cap_counter(&item, &sha);
        notice(shared, item, text, sha, true, Some(key)).await;
    }
    for (item, sha) in found.file {
        let id = shared.new_command_id();
        let mut params = Map::new();
        params.insert("item".into(), json!(item));
        params.insert("sha".into(), json!(sha));
        let p = CmdSubmitParams {
            id: id.clone(),
            kind: CommandKind::ReviewStart.as_str().to_string(),
            params,
            expires_at: None,
            wait_ms: None,
            dry_run: false,
        };
        let Ok(stored) = crate::submit::submit(shared, &herdd(), p, None).await else {
            continue;
        };
        // Nobody waits for the answer to a command herdd files. One refused for good (not for
        // its level) gets a notice: herd files no other for this head.
        let c = &stored["command"];
        if let (Some("refused"), Some(reason)) = (c["status"].as_str(), c["reason"].as_str()) {
            if herd_protocol::act::refused_at_level(reason).is_none() {
                let text = format!(
                    "herd did not start a reviewer for item {item} at {}: review.start {id} was \
                     refused ({reason}). herd does not file it again for this head; to start \
                     one yourself, use herd pr-session",
                    short(&sha)
                );
                notice(shared, item, text, sha, false, None).await;
            }
        }
    }
}

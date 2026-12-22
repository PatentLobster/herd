//! `review.start`: herd starts a reviewer for a ready item's pull request, at the head its
//! ready gate passed (profile.md section 3, "`[reviews]`").
//!
//! The act check ([`check`]) first asks whether that head is due for a review: the item is a
//! `ready` `pr` item with a PR, the gate passed the head the command names since the item last
//! changed state, the forge still reads the PR at that head, nobody gave a verdict for it, no
//! reviewer of the item is at work and herdr is connected. Each of these is `precondition`
//! and is never stored, since it may change a moment later. Then come the checks of
//! `pr_session.start` with task `review` for the PR the item records, with one difference: a
//! reviewer of the item that rests (an earlier round's, its verdict given) doesn't hold the new
//! one back. What those refuse is stored when herdd asks, so herdd's rule sees the answer and
//! asks no more for that head; so is another item tracking the same PR (`item`).
//!
//! The run is `pr_session.start`'s ([`crate::start::run`]), with [`as_pr_session`].

use herd_profile::rights;
use herd_profile::ActiveProfile;
use herd_protocol::act::{ActFacts, CheckCaller, Refusal, HERDR_DOWN};
use herd_protocol::kinds::{verdict_counts, PrSessionStart, ReviewStart};
use herd_protocol::{ActorKind, CommandKind, ErrorCode};
use herd_store::View;
use serde_json::{Map, Value};

use crate::check::{invalid, not_allowed, refuse, Prepared};
use crate::Composer;

fn precondition(reason: &str, message: impl Into<String>) -> Refusal {
    refuse(ErrorCode::Precondition, reason, message, false)
}

fn store_err(e: herd_store::Error) -> Refusal {
    refuse(ErrorCode::Internal, "store", e.to_string(), false)
}

/// The `pr_session.start` a `review.start` runs as: a reviewer on the pull request its item
/// records. None when the params don't decode, or the item is gone or records no PR.
pub(crate) fn as_pr_session(
    view: &View<'_>,
    params: &Map<String, Value>,
) -> herd_store::Result<Option<PrSessionStart>> {
    let Ok(p) = ReviewStart::from_map(params.clone()) else {
        return Ok(None);
    };
    Ok(view.item(&p.item)?.and_then(|i| {
        let (repo, pr) = (i.repo?, i.pr_number?);
        Some(p.as_pr_session(&repo, pr))
    }))
}

/// The act check of `review.start` (herdd and the owner).
pub(crate) fn check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = ReviewStart::from_map(params.clone()).map_err(invalid)?;
    if !rights::may(
        CommandKind::ReviewStart,
        &crate::check::who(caller, false, false),
    ) {
        return Err(not_allowed(
            "only herd itself and the owner file review.start; a planner or a shell starts a \
             reviewer with herd pr-session",
        ));
    }
    let item = view.item(&p.item).map_err(store_err)?.ok_or_else(|| {
        refuse(
            ErrorCode::NotFound,
            "not_found",
            format!("no item {}", p.item),
            false,
        )
    })?;
    let head = match view.review_head(&item).map_err(store_err)? {
        Ok(h) => h,
        Err(w) => return Err(precondition(w.reason, w.why)),
    };
    if !verdict_counts(&p.sha, Some(&head)) {
        return Err(precondition(
            "sha",
            format!(
                "the ready gate of item {} passed {}, not {}",
                item.id,
                &head[..7.min(head.len())],
                p.sha
            ),
        ));
    }
    if let Some(s) = view.reviewer_at_work(&item.id).map_err(store_err)? {
        return Err(precondition(
            "reviewer_busy",
            format!(
                "reviewer {} of item {} is at work",
                s.name.as_deref().unwrap_or(&s.id),
                item.id
            ),
        ));
    }
    if prepared.connected_since.is_none() {
        return Err(precondition(
            HERDR_DOWN,
            format!(
                "herdr is not connected, so herd cannot start a reviewer for item {} now; \
                 nothing was tried",
                item.id
            ),
        ));
    }
    let (Some(repo), Some(pr)) = (item.repo.as_deref(), item.pr_number) else {
        return Err(precondition(
            "pr",
            format!("item {} records no pull request", item.id),
        ));
    };
    let q = p.as_pr_session(repo, pr);
    let facts = crate::check::pr_session_facts(&q, caller, view, profile, composer, prepared, true)
        .map_err(|mut r| {
            // What the start's own checks refuse is herdd's answer for this head.
            if caller.actor == ActorKind::Herdd && r.code != ErrorCode::Internal {
                r.stored = true;
            }
            r
        })?;
    // The PR session's item is the one that tracks the PR; a review is for this item only.
    // Like the start's own checks, that is herdd's answer for this head.
    if facts.item.as_deref() != Some(item.id.as_str()) {
        return Err(refuse(
            ErrorCode::Precondition,
            "item",
            format!(
                "{repo}#{pr} is tracked by item {}, not {}",
                facts.item.as_deref().unwrap_or("none"),
                item.id
            ),
            caller.actor == ActorKind::Herdd,
        ));
    }
    Ok(facts)
}

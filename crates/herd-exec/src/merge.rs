//! `pr.merge`: herd merges an item's pull request, or adds it to the merge queue, on the head
//! its ready gate passed (profile.md section 3, "`[merge]`").
//!
//! The act check ([`check`]) reads only the store: the item's done rule is `pr_merged`, no
//! breaker, band or `lit.force` holds it ([`held`]), it is `ready`, `[merge]` names its
//! repository, and the ready gate passed a head, which the command names (`sha`). The forge's
//! snapshot must still say the PR is open, not a draft, at that head, with the head's own
//! checks green and no review thread that counts; on the queue path also approved. Every one
//! of these fails closed.
//!
//! The run ([`run`]) reads the PR from GitHub once more right after intent, checks the same
//! again on that answer, and only then writes: `enqueuePullRequest` or `mergePullRequest`,
//! each with `expectedHeadOid` set to the head the gate passed, so GitHub refuses as well when
//! the head moved in between. A direct merge uses the method GitHub gives as the default in
//! that repository when the repository allows it, else the only one it allows; herd never
//! picks among several.

use herd_forge::merge::{self as gh, Before, Method};
use herd_forge::{ForgeErrorKind, PrRef};
use herd_profile::files::MergeAct;
use herd_profile::rights;
use herd_profile::ActiveProfile;
use herd_protocol::act::{ActFacts, CheckCaller, Refusal};
use herd_protocol::kinds::{verdict_counts, PrMerge};
use herd_protocol::{CommandKind, DoneRule, ErrorCode, HoldSource, ItemState};
use herd_store::model::{Command, Item, LitHold};
use herd_store::View;
use serde_json::{json, Map, Value};

use crate::check::{not_allowed, refuse, Prepared};
use crate::{End, ExecHandle, Ran};

/// What the act works on: the item's PR, what `[merge]` says to do there, and the head the
/// ready gate passed.
struct Target {
    item: Item,
    pr: PrRef,
    act: MergeAct,
    sha: String,
}

fn precondition(reason: &str, message: impl Into<String>) -> Refusal {
    refuse(ErrorCode::Precondition, reason, message, false)
}

fn store_err(e: herd_store::Error) -> Refusal {
    refuse(ErrorCode::Internal, "store", e.to_string(), false)
}

/// Why no merge of `item` runs while these holds stand, naming each hold that stops it
/// ([`HoldSource::stops_merge`]) and how to lift it; `None` when none does.
pub(crate) fn held(item: &str, holds: &[LitHold]) -> Option<String> {
    let stop: Vec<&LitHold> = holds
        .iter()
        .filter(|h| HoldSource::stored_stops_merge(&h.source))
        .collect();
    if stop.is_empty() {
        return None;
    }
    let what = |h: &LitHold| match HoldSource::parse(&h.source) {
        Ok(HoldSource::Breaker) => format!("a breaker ({})", h.reason),
        Ok(HoldSource::Band) => format!("its lane's band ({})", h.reason),
        Ok(HoldSource::Force) => format!("a lit.force ({})", h.reason),
        Ok(HoldSource::HardStop) => format!("a hard stop ({})", h.reason),
        _ => format!("a {} hold ({})", h.source, h.reason),
    };
    let named: Vec<String> = stop.iter().map(|h| what(h)).collect();
    let flags: Vec<String> = stop.iter().map(|h| format!("--hold {}", h.id())).collect();
    let (it, them) = match stop.len() {
        1 => ("it", "that hold"),
        _ => ("them", "those holds"),
    };
    Some(format!(
        "item {item} is held by {}, so herd merges it for nobody until you lift {them}: clear \
         {it} on the item's panel, or run herd item lit {item} --clear {}",
        named.join(" and "),
        flags.join(" ")
    ))
}

fn target(view: &View<'_>, profile: &ActiveProfile, p: &PrMerge) -> Result<Target, Refusal> {
    let item = view.item(&p.item).map_err(store_err)?.ok_or_else(|| {
        refuse(
            ErrorCode::NotFound,
            "not_found",
            format!("no item {}", p.item),
            false,
        )
    })?;
    if item.done_rule != DoneRule::PrMerged {
        return Err(precondition(
            "done_rule",
            format!("item {} is not done by a merged pull request", item.id),
        ));
    }
    let holds = view.lit_holds(&item.id).map_err(store_err)?;
    if let Some(why) = held(&item.id, &holds) {
        return Err(precondition("held", why));
    }
    if item.state != ItemState::Ready {
        return Err(precondition(
            "state",
            format!(
                "item {} is {}: herd merges only a ready item",
                item.id, item.state
            ),
        ));
    }
    let Some(pr) = item
        .repo
        .as_deref()
        .and_then(|r| PrRef::new(r, item.pr_number?))
    else {
        return Err(precondition(
            "pr",
            format!("item {} records no pull request", item.id),
        ));
    };
    let policy = profile.policy.as_ref().filter(|_| profile.acked);
    let Some(act) = policy.and_then(|p| p.merge.act(&pr.repo())) else {
        return Err(precondition(
            "merge_off",
            format!(
                "policy.toml's [merge] does not name {}: herd merges nothing there",
                pr.repo()
            ),
        ));
    };
    let Some(sha) = view.gate_head(&item).map_err(store_err)? else {
        return Err(precondition(
            "gate",
            format!(
                "the ready gate has not passed a head of {} since item {} last changed state: \
                 run herd milestone ready",
                pr.short(),
                item.id
            ),
        ));
    };
    if let Some(given) = &p.sha {
        if !verdict_counts(given, Some(&sha)) {
            return Err(precondition(
                "sha",
                format!(
                    "the ready gate passed {} at {}, not {given}",
                    pr.short(),
                    gh::short(&sha)
                ),
            ));
        }
    }
    Ok(Target { item, pr, act, sha })
}

/// The act check of `pr.merge` (herdd, the owner, `local`; no session and no rule).
pub(crate) fn check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    _prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = PrMerge::from_map(params.clone()).map_err(|e| Refusal {
        code: e.code,
        reason: "invalid".into(),
        message: e.message,
        stored: false,
    })?;
    if !rights::may(
        CommandKind::PrMerge,
        &crate::check::who(caller, false, false),
    ) {
        return Err(not_allowed(
            "only herd itself and the owner merge a pull request; a session asks the owner",
        ));
    }
    let t = target(view, profile, &p)?;
    let fact = view
        .fact(herd_protocol::FactSource::Forge, &t.pr.subject())
        .map_err(store_err)?
        .ok_or_else(|| {
            precondition(
                "facts_stale",
                format!("herd has not read {} from the forge", t.pr.short()),
            )
        })?;
    let snap = fact.snapshot.to_value();
    gh::verify(
        &t.pr,
        &t.sha,
        t.act == MergeAct::Queue,
        &gh::Facts::of_snapshot(&snap),
    )
    .map_err(|(reason, why)| precondition(reason, why))?;
    Ok(ActFacts {
        plan: Some(t.item.plan_id.clone()),
        item: Some(t.item.id.clone()),
        repo: Some(t.pr.repo()),
        repo_public: crate::check::repo_public(view, &t.pr.repo(), t.pr.number),
        sha: Some(t.sha),
        ..ActFacts::default()
    })
}

/// Why a hard stop may be in play on the pull request a `pr.merge` of `item` would merge:
/// a file it changes matches `[hard_stops].paths`, or herd has not read all of them. None
/// when the policy has no hard stop, or none of the PR's files matches one.
pub fn hard_stop(view: &View<'_>, item: &str, globs: &[String]) -> Option<String> {
    if globs.is_empty() {
        return None;
    }
    let Some(row) = view.item(item).ok().flatten() else {
        return Some(format!("herd cannot read item {item}"));
    };
    let Some(pr) = crate::check::lane_pr(view, &row) else {
        return Some(format!(
            "herd has not read the pull request of item {item}, so it can't rule out a hard stop"
        ));
    };
    if pr.files.is_none() {
        return Some(format!(
            "herd has not read the files {} changes, so it can't rule out a hard stop",
            pr.name
        ));
    }
    pr.hard_stop(globs)
}

/// Runs an approved `pr.merge`.
pub(crate) async fn run(h: &ExecHandle, cmd: Command) -> Ran {
    let kind = CommandKind::PrMerge;
    let params = match cmd.params.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let Ok(p) = PrMerge::from_map(params.clone()) else {
        return Ran::Ended;
    };
    let prepared = h.prepare(kind, &params, None).await;
    let Some(run) = crate::acts::intent(h, kind, &cmd.id, params, prepared).await else {
        return Ran::Ended;
    };
    let end = work(h, &p).await;
    crate::acts::finish(h, run, kind, None, end).await;
    Ran::Ended
}

fn failed(reason: &str, why: impl Into<String>) -> End {
    End::Failed(reason.into(), json!({ "why": why.into() }))
}

async fn work(h: &ExecHandle, p: &PrMerge) -> End {
    let deps = &h.inner.deps;
    let profile = deps.profile.borrow().clone();
    let p2 = p.clone();
    let prof = profile.clone();
    let t = match deps
        .store
        .read(move |v| Ok::<_, herd_store::Error>(target(v, &prof, &p2)))
        .await
    {
        Ok(Ok(t)) => t,
        Ok(Err(r)) => return failed(&r.reason, r.message),
        Err(e) => return failed("store", e.to_string()),
    };
    let Some(client) = deps.forge.clone() else {
        return failed("forge", "herd has no gh program to reach the forge");
    };
    let Some(forge) = profile.profile.as_ref().map(|p| p.forge.clone()) else {
        return failed("forge", "no profile");
    };
    if forge.account.is_empty() {
        return failed("forge", "forge.account is empty");
    }
    let call = |body: Value| {
        let (c, host, account) = (client.clone(), forge.host.clone(), forge.account.clone());
        async move {
            tokio::task::spawn_blocking(move || c.graphql(&host, &account, &body))
                .await
                .unwrap_or_else(|e| {
                    Err(herd_forge::ForgeError::new(
                        ForgeErrorKind::Unavailable,
                        format!("the call was lost: {e}"),
                    ))
                })
        }
    };
    // The PR as GitHub has it now: nothing is written until this answer agrees.
    let before: Before = match call(gh::read_request(&t.pr)).await {
        Ok(answer) => match gh::read_before(&answer) {
            Ok(b) => b,
            Err(why) => return failed("forge", why),
        },
        Err(e) => return failed("forge", e.message),
    };
    if let Err((reason, why)) = gh::verify(&t.pr, &t.sha, t.act == MergeAct::Queue, &before.facts())
    {
        return failed(reason, why);
    }
    let (body, field, method) = match t.act {
        MergeAct::Queue => {
            if before.queued {
                return End::Done(json!({"act": "queue", "head": t.sha, "queued": true,
                                        "already": true}));
            }
            if !before.queue {
                return failed(
                    "no_queue",
                    format!(
                        "the base of {} has no merge queue: [merge] names {} under queue",
                        t.pr.short(),
                        t.pr.repo()
                    ),
                );
            }
            (
                gh::enqueue_request(&before.id, &t.sha),
                "enqueuePullRequest",
                None,
            )
        }
        MergeAct::Direct => {
            let m: Method = match before.method() {
                Ok(m) => m,
                Err(why) => return failed("method", format!("{}: {why}", t.pr.repo())),
            };
            (
                gh::merge_request(&before.id, &t.sha, m),
                "mergePullRequest",
                Some(m),
            )
        }
    };
    match call(body).await {
        Ok(answer) => match gh::written(&answer, field) {
            Ok(v) => {
                let mut out = json!({"act": t.act.as_str(), "head": t.sha});
                match method {
                    Some(m) => {
                        out["merged"] = json!(true);
                        out["method"] = json!(m.as_str());
                        if let Some(sha) = v.pointer("/pullRequest/mergeCommit/oid") {
                            out["merge_sha"] = sha.clone();
                        }
                    }
                    None => {
                        out["queued"] = json!(true);
                        if let Some(n) = v.pointer("/mergeQueueEntry/position") {
                            out["position"] = n.clone();
                        }
                    }
                }
                End::Done(out)
            }
            Err(why) if gh::head_moved(&why) => failed("head_moved", why),
            Err(why) => failed("forge", why),
        },
        // GitHub may have done it: never retried, the next forge read tells.
        Err(e) if e.kind == ForgeErrorKind::Unavailable => {
            End::Unknown(format!("forge: {}", e.message))
        }
        Err(e) => failed("forge", e.message),
    }
}

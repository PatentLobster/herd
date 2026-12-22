//! Reverts of herd's merged pull requests (profile.md section 3, "`[grades]`"). While the
//! acknowledged policy grades lanes, each poll of the forge also reads the newest commits of
//! the base branches that the merged pull requests of the graded runs went into. A commit
//! newer than a run's merge commit whose message says it reverts that pull request, in the
//! words git or GitHub write ([`herd_forge::reverts`]), counts against the run's lane: herd
//! raises one notice of kind `revert` about the item, and the grades count the run as a
//! false positive. Each run is counted once.

use herd_forge::{BaseCommit, BaseRef, PrRef};
use herd_profile::ActiveProfile;
use herd_protocol::{EventKind, FactSource, ItemState, Ms};
use herd_store::model::{EventDraft, Subject};
use herd_store::Tx;

/// The notice kind, which the grades read.
pub(crate) const KIND: &str = "revert";

/// A run whose merged pull request herd looks for a revert of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Watch {
    item: String,
    lane: String,
    pub(crate) pr: PrRef,
    base: String,
    merged_sha: String,
}

/// The counter that remembers herd counted a revert of an item's pull request.
fn counter(item: &str) -> String {
    format!("revert:{item}")
}

/// The graded runs, in every lane's window, whose item is done with a merged pull request
/// herd knows the merge commit and base of, and no revert of it counted yet.
pub(crate) fn watched(
    profile: &ActiveProfile,
    v: &herd_store::View<'_>,
    now: Ms,
) -> herd_store::Result<Vec<Watch>> {
    let mut out = Vec::new();
    for g in crate::grades::read(profile, v, now)? {
        for id in &g.runs {
            if v.counter_latest(&counter(id))?.is_some() {
                continue;
            }
            let Some(item) = v.item(id)?.filter(|i| i.state == ItemState::Done) else {
                continue;
            };
            let Some(pr) = item
                .repo
                .as_deref()
                .zip(item.pr_number)
                .and_then(|(repo, n)| PrRef::new(repo, n))
            else {
                continue;
            };
            let Some(fact) = v.fact(FactSource::Forge, &pr.subject())? else {
                continue;
            };
            let s = fact.snapshot.to_value();
            let text = |k: &str| s[k].as_str().filter(|t| !t.is_empty()).map(str::to_string);
            let (Some(base), Some(merged_sha)) = (text("base"), text("merged_sha")) else {
                continue;
            };
            if s["state"] != "merged" {
                continue;
            }
            out.push(Watch {
                item: id.clone(),
                lane: g.lane.clone(),
                pr,
                base,
                merged_sha,
            });
        }
    }
    Ok(out)
}

/// The base branches to read for `watches`, each once.
pub(crate) fn bases(watches: &[Watch]) -> Vec<BaseRef> {
    let mut out: Vec<BaseRef> = watches
        .iter()
        .map(|w| BaseRef::of(&w.pr, &w.base))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Counts each revert the histories show: for a watched run, the first commit newer than
/// its merge commit that reverts its pull request. One notice per run, ever.
pub(crate) fn record(
    tx: &mut Tx<'_>,
    watches: &[Watch],
    histories: &[(BaseRef, Vec<BaseCommit>)],
    now: Ms,
) -> herd_store::Result<()> {
    for w in watches {
        let base = BaseRef::of(&w.pr, &w.base);
        let Some((_, commits)) = histories.iter().find(|(b, _)| *b == base) else {
            continue;
        };
        // Newest first: what comes after the merge commit is older than it.
        let Some(c) = commits
            .iter()
            .take_while(|c| c.oid != w.merged_sha)
            .find(|c| herd_forge::reverts(&c.message, &w.pr, &w.merged_sha))
        else {
            continue;
        };
        let name = counter(&w.item);
        if tx.counter_latest(&name)?.is_some() {
            continue;
        }
        tx.count(&name, now)?;
        let plan = tx.item(&w.item)?.map(|i| i.plan_id);
        let short: String = c.oid.chars().take(7).collect();
        tx.append_event(
            EventDraft::new(EventKind::NoticeRaised)
                .subject(Subject {
                    plan,
                    item: Some(w.item.clone()),
                    session: None,
                })
                .field("kind", KIND)
                .field("lane", w.lane.as_str())
                .field("pr", w.pr.short())
                .field("commit", c.oid.as_str())
                .field(
                    "text",
                    format!(
                        "Commit {short} on {} reverts {}, the pull request of {}. herd counts \
                         it against lane {}: the run is a false positive in its grades",
                        w.base,
                        w.pr.short(),
                        w.item,
                        w.lane
                    ),
                ),
        )?;
    }
    Ok(())
}

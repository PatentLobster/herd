//! `worktree.remove` (wire.md section 8): herd removes the worktree of a session it closed,
//! through `wt rm`, once `wt` says the worktree can go.
//!
//! One pure [`verdict`] per worktree: remove it, or keep it for exactly one named reason.
//! Facts come from the store (a session of herd's still in the worktree, the item's pull
//! request as the forge last read it) and from the row `wt ls` prints for it, read into
//! [`Prepared`] before the check. What can't be read keeps the worktree.
//!
//! The act check ([`check`]) runs the verdict at submit, at approve and at intent. A reason
//! that waits for the owner (the worktree is dirty, has a commit after its merged pull
//! request, has unpushed commits, isn't merged, or is gone) is a stored refusal, so herdd
//! files no second `worktree.remove` for the session.
//! A reason that passes by itself (a session or a process still in it, an open pull request,
//! a fact `wt` couldn't read) is not stored, and herdd asks again later.
//!
//! The run ([`run`]) first keeps a rescue of the worktree ([`crate::rescue`]): a ref on its
//! head and a copy of its ignored files. With no rescue it removes nothing. Then it runs
//! `wt rm PATH --json`, which checks once more for unsaved work and anything in use, and never
//! deletes the branch.

use std::path::Path;

use herd_profile::ActiveProfile;
use herd_protocol::act::{ActFacts, CheckCaller, Refusal};
use herd_protocol::kinds::WorktreeRemove;
use herd_protocol::{CommandKind, ErrorCode, EventKind, FactSource, SessionState};
use herd_store::model::{Command, EventDraft, Outcome, SessionFilter, Subject};
use herd_store::View;
use serde_json::{json, Map, Value};

use crate::check::{self, refuse, Prepared};
use crate::{ExecHandle, Ran};

/// Why herd keeps a worktree. The first that holds is the one named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// A session of herd's runs in it.
    LiveAgent,
    /// `wt` couldn't read a fact of it, or gave no answer.
    Unknown,
    /// `wt` lists no worktree there.
    Gone,
    /// A process, a pane, a config file or a lock holds it.
    InUse,
    /// Changed or untracked files, ignored files worth keeping, commits on no branch, or
    /// submodules.
    Dirty,
    /// Its item's pull request is open.
    OpenPr,
    /// Its item's pull request merged at another head: a commit was made after it.
    AfterMerge,
    /// Its branch has commits that are on no remote and in no merged pull request.
    Unpushed,
    /// Its branch isn't merged.
    NotMerged,
}

impl Keep {
    /// The reason as stored with the command.
    pub fn as_str(self) -> &'static str {
        match self {
            Keep::LiveAgent => "live_agent",
            Keep::Unknown => "unknown",
            Keep::Gone => "gone",
            Keep::InUse => "in_use",
            Keep::Dirty => "dirty",
            Keep::OpenPr => "open_pr",
            Keep::AfterMerge => "after_merge",
            Keep::Unpushed => "unpushed",
            Keep::NotMerged => "not_merged",
        }
    }

    /// A reason that does not pass by itself: the owner looks at the worktree, so herd asks
    /// no more.
    pub fn lasting(self) -> bool {
        matches!(
            self,
            Keep::Gone | Keep::Dirty | Keep::AfterMerge | Keep::Unpushed | Keep::NotMerged
        )
    }
}

/// What herd does with one worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// `wt rm` may remove it.
    Remove,
    /// It stays, for this reason, said in words.
    Keep(Keep, String),
}

/// The facts of one worktree.
#[derive(Clone, Copy, Debug)]
pub struct Facts<'a> {
    /// The row `wt ls --json` printed for it; `Ok(None)`: `wt` lists none there; `Err`: `wt`
    /// gave no answer.
    pub row: Result<Option<&'a Value>, &'a str>,
    /// A starting or live session of herd's whose folder is in the worktree.
    pub live_agent: Option<&'a str>,
    /// The item's pull request as the forge last read it: its state (`open`, `merged`,
    /// `closed`) and its head.
    pub pr: Option<(&'a str, &'a str)>,
    /// The merged pull request's head is an ancestor of the worktree's head: a commit was made
    /// after the merge. None when not known.
    pub pr_before_head: Option<bool>,
}

/// The one rule: remove a worktree when nothing of herd's runs in it, `wt` read all its
/// facts, nothing holds it, nothing in it is unsaved, its pull request isn't open, and its
/// branch is merged. Merged means in the default branch, no commits of its own, or a head
/// that is the head of the item's merged pull request: a squash merge leaves the branch's
/// commits out of the default branch, and once GitHub deletes the remote branch they are on
/// no remote either, but each of them is in the pull request.
pub fn verdict(f: &Facts<'_>) -> Verdict {
    let keep = |k: Keep, why: String| Verdict::Keep(k, why);
    if let Some(s) = f.live_agent {
        return keep(Keep::LiveAgent, format!("session {s} runs in it"));
    }
    let row = match f.row {
        Err(e) => return keep(Keep::Unknown, format!("wt gave no answer: {e}")),
        Ok(None) => return keep(Keep::Gone, "wt lists no worktree there".into()),
        Ok(Some(r)) => r,
    };
    // Only the registration is left: `wt rm` drops it.
    if row["state"] == "missing" {
        return Verdict::Remove;
    }
    let unknown: Vec<&str> = row["unknown"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let n = |k: &str| row[k].as_u64();
    // When it was last touched is no fact herd reads. The others are: one behind a soft holder
    // (transcripts, process names) unread could hide a live session in it.
    let unknown: Vec<&str> = unknown.into_iter().filter(|u| *u != "touched").collect();
    if !unknown.is_empty() || n("tracked").is_none() || n("untracked").is_none() {
        let folders: Vec<&str> = row["unreadable"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let folders = if folders.is_empty() {
            String::new()
        } else {
            format!(": it can't look inside {}", folders.join(", "))
        };
        return keep(
            Keep::Unknown,
            format!(
                "wt could not read all of it ({}){folders}",
                unknown.join(", ")
            ),
        );
    }
    // Every holder keeps it, the ones `wt rm` only warns about too (a shell at its prompt in
    // it, a live session that mentioned its path): nobody is there to see whether it is done
    // with the worktree, so herd doesn't remove it from under it.
    let holders: Vec<String> = row["holders"]
        .as_array()
        .into_iter()
        .flatten()
        .map(holder)
        .collect();
    if !holders.is_empty() {
        return keep(Keep::InUse, format!("in use by {}", holders.join(", ")));
    }
    if !row["locked"].is_null() && row["lock_stale"] != true {
        return keep(Keep::InUse, "locked".into());
    }
    let mut unsaved = Vec::new();
    if let Some(c) = n("tracked").filter(|c| *c > 0) {
        unsaved.push(format!("{c} changed"));
    }
    if let Some(c) = n("untracked").filter(|c| *c > 0) {
        unsaved.push(format!("{c} untracked"));
    }
    if row["ignored_keep"]
        .as_array()
        .is_some_and(|k| !k.is_empty())
    {
        unsaved.push("ignored files worth keeping".into());
    }
    if row["reachable"] == false {
        unsaved.push("commits on no branch".into());
    }
    if row["submodules"] == true {
        unsaved.push("submodules".into());
    }
    if !unsaved.is_empty() {
        return keep(Keep::Dirty, unsaved.join(", "));
    }
    if f.pr.is_some_and(|(state, _)| state == "open") {
        return keep(Keep::OpenPr, "its pull request is open".into());
    }
    let head = row["head"].as_str().unwrap_or("");
    let in_merged_pr =
        f.pr.is_some_and(|(state, h)| state == "merged" && head.len() >= 7 && h.starts_with(head));
    if row["in_main"] == true || n("unique") == Some(0) || in_merged_pr {
        return Verdict::Remove;
    }
    if let Some((_, h)) =
        f.pr.filter(|(state, _)| *state == "merged")
            .filter(|_| f.pr_before_head == Some(true))
    {
        let short = |s: &str| s.chars().take(7).collect::<String>();
        let unpushed = match n("unpushed").filter(|c| *c > 0) {
            Some(c) => format!(", and its branch has {c} commits on no remote"),
            None => String::new(),
        };
        return keep(
            Keep::AfterMerge,
            format!(
                "its head {} is after the head of its merged pull request ({}): a commit was \
                 made after the merge{unpushed}",
                short(head),
                short(h)
            ),
        );
    }
    match n("unpushed").filter(|c| *c > 0) {
        Some(c) => keep(
            Keep::Unpushed,
            format!(
                "its branch has {c} commits that are on no remote and in no merged pull request"
            ),
        ),
        None => keep(Keep::NotMerged, "its branch isn't merged".into()),
    }
}

/// One holder of a `wt ls` row in words: its label, and what it is when `wt rm` only warns
/// about it.
fn holder(h: &Value) -> String {
    let label = h["label"]
        .as_str()
        .or(h["kind"].as_str())
        .unwrap_or("something wt found");
    let what = match (h["kind"].as_str(), h["strength"].as_str()) {
        (Some("shell"), _) => " (a shell at its prompt in it)",
        (Some("transcript"), _) => " (a live session that mentioned its path)",
        (Some("process"), Some("soft")) => " (a process that names a folder of the same name)",
        _ => "",
    };
    format!("{label}{what}")
}

/// The item's pull request of `session` as the forge last read it: (state, head).
pub(crate) fn pr_of(view: &View<'_>, session: &str) -> Option<(String, String)> {
    let s = view.session(session).ok()??;
    let item = view.item(s.item_id.as_deref()?).ok()??;
    let pr = herd_forge::PrRef::new(item.repo.as_deref()?, item.pr_number?)?;
    let v = view
        .fact(FactSource::Forge, &pr.subject())
        .ok()??
        .snapshot
        .to_value();
    Some((
        v["state"].as_str()?.to_string(),
        v["head"].as_str()?.to_string(),
    ))
}

/// Whether `ancestor` is an ancestor of `head` in the repository at `repo`. None when git
/// can't tell (a commit it doesn't have).
pub(crate) fn is_ancestor(repo: &str, ancestor: &str, head: &str) -> Option<bool> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", ancestor, head])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    match out.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

fn store_err(e: herd_store::Error) -> Refusal {
    refuse(ErrorCode::Internal, "store", e.to_string(), false)
}

/// The session `worktree.remove` names, its worktree, and that worktree's repository (the
/// item's): what [`crate::ExecHandle::prepare`] asks `wt` about.
pub(crate) fn target(view: &View<'_>, session: &str) -> Option<(String, String)> {
    let s = view.session(session).ok()??;
    let path = s.worktree?;
    let repo = view.item(s.item_id.as_deref()?).ok()??.repo?;
    Some((repo, path))
}

/// The act check of `worktree.remove`: herdd or the owner names an ended session herd
/// started, with a worktree under `[paths] worktrees_root`, and the [`verdict`] says remove.
pub(crate) fn check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = WorktreeRemove::from_map(params.clone()).map_err(|e| Refusal {
        code: e.code,
        reason: "invalid".into(),
        message: e.message,
        stored: false,
    })?;
    if !herd_profile::rights::may(
        CommandKind::WorktreeRemove,
        &check::who(caller, false, false),
    ) {
        return Err(check::not_allowed(
            "only herdd and the owner remove a worktree",
        ));
    }
    let sid = p.session.as_str();
    let s = view.session(sid).map_err(store_err)?.ok_or_else(|| {
        refuse(
            ErrorCode::NotFound,
            "not_found",
            format!("no session {sid}"),
            false,
        )
    })?;
    if s.role.is_none() {
        return Err(check::not_allowed(format!(
            "session {sid} is not managed by herd (no role); herd removes no worktree it did \
             not make"
        )));
    }
    if matches!(s.state, SessionState::Starting | SessionState::Live) {
        return Err(refuse(
            ErrorCode::Precondition,
            "state",
            format!("session {sid} is {}: close it first", s.state),
            false,
        ));
    }
    let Some(path) = s.worktree.clone() else {
        return Err(refuse(
            ErrorCode::Precondition,
            "no_worktree",
            format!("session {sid} has no worktree"),
            false,
        ));
    };
    let root = profile
        .profile
        .as_ref()
        .map(|p| p.paths.worktrees_root.trim_end_matches('/').to_string())
        .unwrap_or_default();
    let canon_root = herd_profile::harness::canonical(Path::new(&root)).unwrap_or(root);
    if canon_root.is_empty() || !path.starts_with(&format!("{canon_root}/")) {
        return Err(refuse(
            ErrorCode::Refused,
            "outside_root",
            format!("{path} is not under [paths] worktrees_root; herd removes nothing there"),
            true,
        ));
    }
    let item = match s.item_id.as_deref() {
        Some(i) => view.item(i).map_err(store_err)?,
        None => None,
    };
    let fact = item
        .as_ref()
        .and_then(|i| herd_forge::PrRef::new(i.repo.as_deref()?, i.pr_number?))
        .map(|pr| view.fact(FactSource::Forge, &pr.subject()))
        .transpose()
        .map_err(store_err)?
        .flatten()
        .map(|f| f.snapshot.to_value());
    let pr = fact
        .as_ref()
        .and_then(|v| Some((v["state"].as_str()?, v["head"].as_str()?)));
    let inside = |dir: &Option<String>| {
        dir.as_deref()
            .is_some_and(|d| Path::new(d).starts_with(&path))
    };
    let live = view
        .sessions(&SessionFilter {
            states: vec![SessionState::Starting, SessionState::Live],
            ..SessionFilter::default()
        })
        .map_err(store_err)?
        .into_iter()
        .find(|o| o.id != s.id && (inside(&o.worktree) || inside(&o.cwd)))
        .map(|o| o.id);
    let row = match &prepared.worktree_row {
        Some(Ok(r)) => Ok(r.as_ref()),
        Some(Err(e)) => Err(e.as_str()),
        None => Err("herd did not ask wt"),
    };
    let facts = Facts {
        row,
        live_agent: live.as_deref(),
        pr,
        pr_before_head: prepared.worktree_pr_before_head,
    };
    match verdict(&facts) {
        Verdict::Remove => Ok(ActFacts {
            session: Some(s.id.clone()),
            plan: s.plan_id.clone(),
            item: s.item_id.clone(),
            repo: item.and_then(|i| i.repo),
            ..ActFacts::default()
        }),
        Verdict::Keep(k, why) => Err(refuse(
            ErrorCode::Precondition,
            k.as_str(),
            format!("herd keeps the worktree {path}: {why}"),
            k.lasting(),
        )),
    }
}

/// Runs one approved `worktree.remove`: the intent's checks (the verdict again on a fresh
/// row), then `wt rm PATH --json`. When `wt` keeps the worktree after all, the command ends
/// `failed` with `wt`'s answer and a notice says so.
pub(crate) async fn run(h: &ExecHandle, cmd: Command) -> Ran {
    let kind = CommandKind::WorktreeRemove;
    let deps = &h.inner.deps;
    let params = match cmd.params.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let Ok(p) = WorktreeRemove::from_map(params.clone()) else {
        return Ran::Ended;
    };
    let prepared = h.prepare(kind, &params, None).await;
    let Some(run) = crate::acts::intent(h, kind, &cmd.id, params, prepared).await else {
        return Ran::Ended;
    };
    let sid = p.session.clone();
    let s2 = sid.clone();
    let path = deps
        .store
        .read(move |v| v.session(&s2))
        .await
        .ok()
        .flatten()
        .and_then(|s| s.worktree)
        .unwrap_or_default();
    let s4 = sid.clone();
    let item = deps
        .store
        .read(move |v| v.session(&s4))
        .await
        .ok()
        .flatten()
        .and_then(|s| s.item_id);
    let max_mb = deps
        .profile
        .borrow()
        .policy
        .as_ref()
        .and_then(|p| p.cleanup)
        .unwrap_or_default()
        .rescue_max_mb;
    let wt = deps.worktrees.clone();
    let (p2, s5, root, now) = (
        path.clone(),
        sid.clone(),
        crate::rescue::dir(&deps.home),
        h.now(),
    );
    let removed = tokio::task::spawn_blocking(move || {
        let rebuilt = wt.rebuilt();
        let ask = crate::rescue::Ask {
            worktree: Path::new(&p2),
            session: &s5,
            item: item.as_deref(),
            root: &root,
            now,
            max_bytes: u64::from(max_mb) * 1024 * 1024,
            rebuilt: &rebuilt,
        };
        let rescue = crate::rescue::keep(&ask).map_err(|e| (true, e))?;
        wt.remove(&p2).map(|v| (v, rescue)).map_err(|e| (false, e))
    })
    .await
    .unwrap_or_else(|e| Err((false, format!("failed: the call was lost: {e}"))));
    let (oc, notice) = match removed {
        Ok((v, rescue)) => {
            // What the rescue didn't keep is gone with the worktree: say so.
            let notice = rescue.as_ref().filter(|r| r.left_out > 0).map(|r| {
                format!(
                    "worktree.remove of {sid} removed {path}, and its rescue left out {} ignored paths (past rescue_max_mb, links, or ones herd couldn't read): {} names them",
                    r.left_out,
                    r.dir.join("left-out.txt").display()
                )
            });
            (
                Outcome::Done {
                    result: Some(json!({
                        "session": sid, "path": path, "branch": v["branch"], "removed": true,
                        "rescue": rescue.map(|r| json!({
                            "ref": r.reference, "head": r.head, "dir": r.dir.to_string_lossy(),
                            "copied": r.copied, "left_out": r.left_out,
                        })),
                    })),
                },
                notice,
            )
        }
        Err((true, e)) => (
            Outcome::Failed {
                reason: "rescue".into(),
                result: Some(json!({ "session": sid, "path": path, "rescue": e })),
            },
            Some(format!(
                "worktree.remove of {sid} removed nothing: herd could not keep a rescue of \
                 it ({e}). The worktree {path} stays"
            )),
        ),
        Err((false, e)) => (
            Outcome::Failed {
                reason: "wt".into(),
                result: Some(json!({ "session": sid, "path": path, "wt": e })),
            },
            Some(format!(
                "worktree.remove of {sid} removed nothing: wt said {e}. The worktree {path} stays"
            )),
        ),
    };
    let s3 = sid.clone();
    let _ = deps
        .store
        .finish_with(run, oc, move |tx, _| {
            if let Some(text) = notice {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .subject(Subject::session(&s3))
                        .field("kind", "cleanup")
                        .field("text", text),
                )?;
            }
            Ok(())
        })
        .await;
    Ran::Ended
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "abc1234def0000000000000000000000000000ff";

    /// The item's pull request: its state and head.
    type PrFact = Option<(&'static str, &'static str)>;

    /// A clean worktree of a branch with commits of its own, at `HEAD`, pushed.
    fn clean() -> Value {
        json!({
            "path": "/w/app/feature", "state": "ok", "head": "abc1234def",
            "locked": null, "lock_stale": false, "tracked": 0, "untracked": 0,
            "ignored_keep": [], "reachable": true, "submodules": false, "holders": [],
            "unknown": [], "unique": 3, "in_main": false, "unpushed": 0,
        })
    }

    fn with(edit: impl FnOnce(&mut Value)) -> Value {
        let mut r = clean();
        edit(&mut r);
        r
    }

    fn of(row: &Value, pr: Option<(&str, &str)>) -> Verdict {
        // A head that isn't the merged one is after it, unless a test says otherwise.
        let after = pr.is_some_and(|(_, h)| !h.starts_with(row["head"].as_str().unwrap_or("-")));
        verdict(&Facts {
            row: Ok(Some(row)),
            live_agent: None,
            pr,
            pr_before_head: after.then_some(true),
        })
    }

    /// A worktree whose head is behind its merged pull request's head (a commit was pushed
    /// from GitHub's page) or beside it had no commit after the merge: not `after_merge`.
    #[test]
    fn after_merge_only_when_the_merged_head_is_behind_the_worktree() {
        let merged = Some(("merged", HEAD));
        let row = with(|r| r["head"] = json!("9999999999"));
        for before in [Some(false), None] {
            let v = verdict(&Facts {
                row: Ok(Some(&row)),
                live_agent: None,
                pr: merged,
                pr_before_head: before,
            });
            assert_eq!(reason(v), "not_merged", "{before:?}");
        }
        let v = verdict(&Facts {
            row: Ok(Some(&row)),
            live_agent: None,
            pr: merged,
            pr_before_head: Some(true),
        });
        assert_eq!(reason(v), "after_merge");
    }

    /// Unattended, every holder keeps the worktree, also the ones `wt rm` only warns about:
    /// a live session that works in it by its full path, a shell at its prompt in it, a
    /// process that names it by its folder's name. PR #71 dropped them, so herd removed a
    /// worktree a live agent herd didn't start was working in. The reason names each.
    #[test]
    fn every_holder_keeps_a_worktree_the_soft_ones_too() {
        let merged = Some(("merged", HEAD));
        for (h, said) in [
            (
                json!({"kind": "transcript", "strength": "soft", "label": "claude:lead"}),
                "claude:lead (a live session that mentioned its path)",
            ),
            (
                json!({"kind": "shell", "strength": "soft", "label": "zsh:12", "pid": 12}),
                "zsh:12 (a shell at its prompt in it)",
            ),
            (
                json!({"kind": "process", "strength": "soft", "label": "process:9 (parent 1)"}),
                "process:9 (parent 1) (a process that names a folder of the same name)",
            ),
            (
                json!({"kind": "cwd", "strength": "hard", "label": "vim:7", "pid": 7}),
                "vim:7",
            ),
            (json!({"kind": "cwd"}), "cwd"),
        ] {
            let row = with(|r| r["holders"] = json!([h]));
            match of(&row, merged) {
                Verdict::Keep(Keep::InUse, why) => {
                    assert_eq!(why, format!("in use by {said}"), "{h}")
                }
                v => panic!("{h}: {v:?}"),
            }
        }
        // An unread fact behind a soft holder keeps it too; when it was last touched doesn't.
        for u in ["transcripts", "process names"] {
            let row = with(|r| r["unknown"] = json!([u]));
            assert_eq!(reason(of(&row, merged)), "unknown", "{u}");
        }
        let row = with(|r| r["unknown"] = json!(["touched"]));
        assert_eq!(of(&row, merged), Verdict::Remove);
        // Folders wt couldn't look inside are named.
        let row = with(|r| {
            r["unknown"] = json!(["unreadable folders"]);
            r["unreadable"] = json!(["config"]);
        });
        match of(&row, merged) {
            Verdict::Keep(Keep::Unknown, why) => assert!(why.ends_with("inside config"), "{why}"),
            v => panic!("{v:?}"),
        }
    }

    fn reason(v: Verdict) -> &'static str {
        match v {
            Verdict::Remove => "remove",
            Verdict::Keep(k, _) => k.as_str(),
        }
    }

    /// Each fact keeps the worktree with its own reason, and only a merged, clean worktree
    /// that nothing holds goes. The mistakes this catches: a squash merge read as unmerged
    /// (its commits are in no branch of the remote once GitHub deletes it), and anything
    /// unread or unsaved read as fine.
    #[test]
    fn one_verdict_per_worktree() {
        let merged = Some(("merged", HEAD));
        // A squash merge: the head is the merged pull request's head.
        assert_eq!(of(&clean(), merged), Verdict::Remove);
        assert_eq!(
            reason(of(&with(|r| r["unpushed"] = json!(3)), merged)),
            "remove"
        );
        // Merged into the default branch, or no commits of its own: no pull request needed.
        assert_eq!(
            of(&with(|r| r["in_main"] = json!(true)), None),
            Verdict::Remove
        );
        assert_eq!(of(&with(|r| r["unique"] = json!(0)), None), Verdict::Remove);
        // Only the registration is left.
        assert_eq!(of(&json!({"state": "missing"}), None), Verdict::Remove);
        let rows: Vec<(Value, PrFact, &str)> = vec![
            // A commit after the merged head is not in the pull request.
            (
                with(|r| r["head"] = json!("9999999999")),
                merged,
                "after_merge",
            ),
            (
                with(|r| {
                    r["head"] = json!("9999999999");
                    r["unpushed"] = json!(1)
                }),
                merged,
                "after_merge",
            ),
            (clean(), None, "not_merged"),
            (clean(), Some(("closed", HEAD)), "not_merged"),
            (clean(), Some(("open", HEAD)), "open_pr"),
            (with(|r| r["tracked"] = json!(2)), merged, "dirty"),
            (with(|r| r["untracked"] = json!(1)), merged, "dirty"),
            (
                with(|r| r["ignored_keep"] = json!([".env"])),
                merged,
                "dirty",
            ),
            (with(|r| r["reachable"] = json!(false)), merged, "dirty"),
            (with(|r| r["submodules"] = json!(true)), merged, "dirty"),
            (
                with(|r| r["holders"] = json!([{"label": "vim (pid 7)"}])),
                merged,
                "in_use",
            ),
            (with(|r| r["locked"] = json!("keep")), merged, "in_use"),
            (
                with(|r| r["unknown"] = json!(["status"])),
                merged,
                "unknown",
            ),
            (with(|r| r["tracked"] = Value::Null), merged, "unknown"),
            // Unread facts come before anything else: a dirty row whose holders weren't read.
            (
                with(|r| {
                    r["tracked"] = json!(1);
                    r["unknown"] = json!(["processes"])
                }),
                merged,
                "unknown",
            ),
        ];
        for (row, pr, want) in rows {
            assert_eq!(reason(of(&row, pr)), want, "{row}");
        }
        // A stale lock (its process is gone) holds nothing.
        let stale = with(|r| {
            r["locked"] = json!("claude agent (pid 1)");
            r["lock_stale"] = json!(true)
        });
        assert_eq!(of(&stale, merged), Verdict::Remove);
        // A session of herd's in it, no answer from wt, and no row at all.
        let row = clean();
        let f = |live, row| Facts {
            row,
            live_agent: live,
            pr: merged,
            pr_before_head: None,
        };
        assert_eq!(
            reason(verdict(&f(Some("s_1"), Ok(Some(&row))))),
            "live_agent"
        );
        assert_eq!(reason(verdict(&f(None, Err("exit 9")))), "unknown");
        assert_eq!(reason(verdict(&f(None, Ok(None)))), "gone");
    }

    /// What waits for the owner is stored, so herdd asks once; what passes by itself is
    /// asked again.
    #[test]
    fn lasting_reasons_are_the_owners() {
        for k in [
            Keep::Dirty,
            Keep::AfterMerge,
            Keep::Unpushed,
            Keep::NotMerged,
            Keep::Gone,
        ] {
            assert!(k.lasting(), "{k:?}");
        }
        for k in [Keep::LiveAgent, Keep::Unknown, Keep::InUse, Keep::OpenPr] {
            assert!(!k.lasting(), "{k:?}");
        }
    }
}

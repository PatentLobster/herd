//! `session.start` from intent to the end of the command.

use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use herd_composer::{Read, ReadKind, StartDialog};
use herd_profile::harness::{self, CwdMode, Dialect, IdSource, Vars};
use herd_profile::template;
use herd_protocol::kinds::{DispatchNext, PrSessionStart, SessionStart};
use herd_protocol::{CommandKind, Ms, Role, SessionStatus};
use herd_store::model::{
    Command, ItemPatch, NewItem, NewSession, Origin, Outcome, Redecision, Restart, SessionEnd,
    SessionPatch, SessionState, Subject,
};
use herd_store::{Intent, IntentCheck};
use herdr_client::{
    AgentInfo, AgentStartParams, Client, ClientConfig, ErrorCode, PaneReadParams, ReadFormat,
    ReadSource,
};
use serde_json::{json, Map, Value};

use crate::check::{self, caller_of, contract_ctx, decide_at_intent, role_cfg, submit_check};
use crate::gate::{self, Pre, Typed};
use crate::panes::{self, PlaceErr};
use crate::{End, ExecHandle, HerdrAccess};

/// What happens to the session row when the command ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Row {
    /// `end_session(Exited)`.
    Exited,
    /// Left as it is (`starting` for observation, or `live`).
    Keep,
}

pub(crate) struct Result_ {
    pub(crate) end: End,
    pub(crate) row: Row,
    pub(crate) notice: Option<String>,
}

fn failed(reason: &str, row: Row, steps: &[Value]) -> Result_ {
    Result_ {
        end: End::Failed(reason.to_string(), json!({ "steps": steps })),
        row,
        notice: None,
    }
}

fn uuid(entropy: &dyn herd_store::inject::Entropy) -> String {
    let mut b = [0u8; 16];
    entropy.fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// How long herd asks again when herdr calls the pane it just created busy.
const PANE_BUSY_RETRY: Duration = Duration::from_secs(5);

/// How long a start waits, at most, for herdd to say whether herdr went away
/// ([`Lifetime::went_away`]): longer than herdd waits for two answers of herdr's in a row.
const HERDD_READS: Duration = Duration::from_secs(7);

pub(crate) fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, path)
}

/// A worktree a start runs in, made (or reused) through `wt` before the pane.
#[derive(Clone, Debug)]
pub(crate) struct WtWant {
    pub(crate) repo: String,
    pub(crate) branch: String,
    /// The branch exists on the remote (a PR's): `wt open`; else `wt new`.
    pub(crate) existing: bool,
}

/// `session.start`, `dispatch.next` as the start of its item's worker, and
/// `pr_session.start` as a start of its role in the PR's worktree: the adhoc item that tracks
/// the PR is made in the intent's transaction when none does. `review.start` runs as the
/// `pr_session.start` of a reviewer on its item's pull request.
pub(crate) async fn run(h: &ExecHandle, cmd: Command) {
    let deps = &h.inner.deps;
    let id = cmd.id.clone();
    let Some(session_id) = cmd.session_id.clone() else {
        return;
    };
    let params = match cmd.params.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let kind = CommandKind::parse(&cmd.kind).unwrap_or(CommandKind::SessionStart);
    // A review runs as a PR session on the pull request its item records.
    let review = if kind == CommandKind::ReviewStart {
        let p2 = params.clone();
        match deps
            .store
            .read(move |v| crate::review::as_pr_session(v, &p2))
            .await
        {
            Ok(Some(q)) => Some(q),
            _ => return,
        }
    } else {
        None
    };
    let (p, pr) = if matches!(kind, CommandKind::PrSessionStart | CommandKind::ReviewStart) {
        let q = match review {
            Some(q) => q,
            None => match PrSessionStart::from_map(params.clone()) {
                Ok(q) => q,
                Err(_) => return,
            },
        };
        let p = SessionStart {
            role: q.role(),
            plan: None,
            item: None,
            harness: q.harness.clone(),
            perm: q.perm,
            model: q.model.clone(),
            resume: None,
            repo: Some(q.repo.clone()),
            workspace: q.workspace.clone(),
            focus: None,
            force: false,
            prompt: None,
            cwd: None,
        };
        (p, Some(q))
    } else if kind == CommandKind::DispatchNext {
        // A dispatch runs as the start of its item's worker (wire.md section 8).
        let Ok(q) = DispatchNext::from_map(params.clone()) else {
            return;
        };
        (q.as_start(), None)
    } else {
        let Ok(p) = SessionStart::from_map(params.clone()) else {
            return;
        };
        (p, None)
    };
    // A dispatch herd filed itself has nobody waiting for its answer. When it is refused or
    // fails, a notice says so (`dispatch_notice`): the item is never left unstarted in silence.
    let own_dispatch = (kind == CommandKind::DispatchNext
        && cmd.actor_kind == herd_protocol::ActorKind::Herdd.as_str())
    .then(|| p.item.clone())
    .flatten();
    let prepared = h.prepare(kind, &params, Some(session_id.clone())).await;
    let profile = deps.profile.borrow().clone();
    let composer = deps.composer.clone();
    let taken: HashSet<String> = deps
        .herdr
        .agents()
        .iter()
        .filter_map(|a| a.name.clone())
        .collect();
    let harness = match &pr {
        // A review's harness may follow its item's worker (`by_worker`).
        Some(q) => {
            let (pf, q) = (profile.clone(), q.clone());
            deps.store
                .read(move |v| Ok::<_, herd_store::Error>(check::pr_harness(v, &pf, &q)))
                .await
                .unwrap_or_else(|_| role_cfg(&profile, p.role).default)
        }
        None => p
            .harness
            .clone()
            .unwrap_or_else(|| role_cfg(&profile, p.role).default),
    };
    let preassigned = profile
        .manifests
        .get(&harness)
        .filter(|m| m.session.id == IdSource::Preassign)
        .map(|_| uuid(&*deps.entropy));
    let start_version = prepared.versions.get(&harness).cloned();
    let worker_cwd = profile
        .profile
        .as_ref()
        .map(|pp| pp.paths.worker_cwd().to_string());
    let sid = session_id.clone();
    let p2 = p.clone();
    let pr2 = pr.clone();
    // data.md section 5: a resume of a `lost` row starts that row again in place, and a
    // failed start leaves it `lost`, so it can be resumed again.
    let sid0 = session_id.clone();
    let resuming_row = p.resume.is_some()
        && matches!(
            deps.store.read(move |v| v.session(&sid0)).await,
            Ok(Some(ref s)) if s.state == SessionState::Lost
        );
    let intent = deps
        .store
        .record_intent(id.clone(), move |tx, cmd| {
            let caller = caller_of(cmd, tx);
            let facts =
                match submit_check(kind, &params, &caller, tx, &profile, &*composer, &prepared) {
                    Ok(f) => f,
                    // Past a `[dispatch]` limit a `dispatch.next` waits: it goes back to
                    // `suggested`, and herdd files it again when there is room.
                    Err(r) if kind == CommandKind::DispatchNext && r.reason == "cap" => {
                        return Ok(IntentCheck::BackToSuggested {
                            reason: "cap".into(),
                            again: Redecision::keep(),
                        });
                    }
                    Err(r) => {
                        return Ok(IntentCheck::Refuse { reason: r.reason });
                    }
                };
            // data.md section 7: the stored rendered text is what gets typed, whatever the
            // template says now; re-rendering only checks that the variables still resolve.
            // The decision again, under the one rule every act shares: a start herd approved
            // by itself at `auto` waits for the owner once its level is lower.
            let decided = decide_at_intent(kind, cmd, &facts, &caller, tx, &profile, prepared.now);
            if decided != IntentCheck::Go {
                return Ok(decided);
            }
            let item_key = facts
                .item
                .as_deref()
                .and_then(|i| i.split_once('/'))
                .map(|(_, k)| k.to_string());
            let rule = crate::check::routine_rule(&p2, &caller);
            let name = harness::agent_name(
                p2.role,
                facts.plan.as_deref(),
                item_key.as_deref(),
                rule.as_deref(),
                &|n| taken.contains(n),
            );
            let harness_id = facts.harness.clone().unwrap_or_default();
            let mut harness_session = preassigned.clone();
            if let Some(hs) = &p2.resume {
                match tx.session(&sid)? {
                    // The row that holds the id starts again in place, keeping its plan,
                    // item, role and name (a new name only when herdr has another agent of
                    // that name now).
                    Some(row) if row.state == SessionState::Lost => {
                        tx.restart_session(&sid, Restart::Resume, facts.perm, facts.model.clone())?;
                        let keep = row.name.as_deref().is_some_and(|n| !taken.contains(n));
                        tx.update_session(
                            &sid,
                            SessionPatch {
                                harness_version: Some(start_version.clone()),
                                name: (!keep).then(|| Some(name.clone())),
                                ..SessionPatch::default()
                            },
                            "resumed",
                        )?;
                        return Ok(IntentCheck::Go);
                    }
                    _ => {
                        // An exited holder gives the id up; the new row takes it.
                        if let Some(old) = tx.session_by_harness_id(&harness_id, hs)? {
                            if old.state == SessionState::Exited {
                                tx.release_harness_id(&old.id)?;
                            }
                        }
                        harness_session = Some(hs.clone());
                    }
                }
            }
            // A PR session's item: the one that tracks the PR, else the adhoc one, made now.
            if let (Some(q), Some(item_id)) = (&pr2, &facts.item) {
                let fact = tx.fact(
                    herd_protocol::FactSource::Forge,
                    &format!("pr:{}#{}", q.repo, q.pr),
                )?;
                let snap = fact.map(|f| f.snapshot.to_value()).unwrap_or_default();
                let branch = snap["branch"].as_str().map(str::to_string);
                match tx.item(item_id)? {
                    None => {
                        let key = item_id.split_once('/').map(|(_, k)| k).unwrap_or_default();
                        let mut n = NewItem::new("adhoc", key, herd_protocol::DoneRule::PrMerged);
                        // The PR's title is for the owner's board: whoever opened the PR wrote
                        // it, so an agent reads herd's words naming the PR instead
                        // (`template::title_for_agents`).
                        n.title = snap["title"].as_str().unwrap_or_default().to_string();
                        n.extra
                            .insert("pr_ref".into(), json!(format!("{}#{}", q.repo, q.pr)));
                        n.repo = Some(q.repo.clone());
                        n.pr_number = Some(q.pr);
                        n.branch = branch;
                        tx.create_item(n)?;
                    }
                    Some(i) => {
                        // An existing item was found by this repository and PR when the
                        // start was checked, so its repository is set and this leaves it
                        // alone: the item changes no lane here. A change that lets this
                        // write a repository must keep the item Lit as `item.set` does
                        // (profile.md section 3, "Lanes").
                        tx.set_item(
                            item_id,
                            ItemPatch {
                                repo: i.repo.is_none().then(|| Some(q.repo.clone())),
                                pr_number: i.pr_number.is_none().then_some(Some(q.pr)),
                                branch: i.branch.is_none().then(|| branch.clone()),
                                ..ItemPatch::default()
                            },
                        )?;
                    }
                }
            }
            let mut new = NewSession::new(harness_id, Some(p2.role));
            new.id = Some(sid.clone());
            new.harness_session_id = harness_session;
            new.name = Some(name);
            new.plan_id = facts.plan.clone();
            new.item_id = facts.item.clone();
            // A routine starts in the folder its rule names (wire.md section 8).
            new.cwd = if p2.role == Role::Routine {
                p2.cwd.clone()
            } else {
                worker_cwd.clone()
            };
            new.perm = facts.perm;
            new.model = facts.model.clone();
            // The version probed for this start is the one typing checks later,
            // also after a herdd restart or a background update of the binary.
            new.harness_version = start_version.clone();
            tx.create_session(new)?;
            Ok(IntentCheck::Go)
        })
        .await;
    let run = match intent {
        Ok(Intent::Started(run)) => run,
        Ok(Intent::NotStarted(c)) if c.status == herd_protocol::CommandStatus::Refused => {
            let text = own_dispatch.as_deref().and_then(|item| {
                let reason = c.reason.as_deref().unwrap_or("refused");
                herd_protocol::act::dispatch_notice(item, &id, false, reason)
                    .map(|text| (item.to_string(), text))
            });
            if let Some((item, text)) = text {
                let _ = deps
                    .store
                    .write(Origin::herdd(), move |tx| {
                        tx.append_event(dispatch_notice_event(&item, text))
                            .map(drop)
                    })
                    .await;
            }
            return;
        }
        _ => return,
    };
    // A resume types no prompt (harness.md section 3, "Resuming").
    let rendered = match p.resume {
        Some(_) => None,
        None => Some(run.command().rendered.clone().unwrap_or_default()),
    };
    // The PR session's worktree: the PR's branch, which exists on the remote.
    let want = match &pr {
        Some(q) => {
            let subject = format!("pr:{}#{}", q.repo, q.pr);
            let branch = deps
                .store
                .read(move |v| v.fact(herd_protocol::FactSource::Forge, &subject))
                .await
                .ok()
                .flatten()
                .and_then(|f| f.snapshot.to_value()["branch"].as_str().map(str::to_string));
            branch.map(|branch| WtWant {
                repo: q.repo.clone(),
                branch,
                existing: true,
            })
        }
        None => None,
    };
    let mut steps: Vec<Value> = Vec::new();
    let res = tokio::select! {
        r = steps_of(h, &id, &session_id, p.role, rendered.as_deref(), want, &mut steps) => r,
        _ = h.cancelled() => {
            h.note_cancelled(&id);
            Result_ { end: End::Unknown("shutdown".into()), row: Row::Keep, notice: None }
        }
    };
    let sid = session_id.clone();
    let cid = id.clone();
    let outcome = match &res.end {
        End::Done(v) => Outcome::Done {
            result: Some(v.clone()),
        },
        End::Failed(r, v) => Outcome::Failed {
            reason: r.clone(),
            result: Some(v.clone()),
        },
        End::Unknown(r) => Outcome::Unknown { reason: r.clone() },
    };
    let done = matches!(res.end, End::Done(_));
    let unknown = matches!(res.end, End::Unknown(_));
    let shutdown = matches!(&res.end, End::Unknown(r) if r == "shutdown");
    let row = res.row;
    let notice = res.notice.clone();
    let reason_text = match &res.end {
        End::Failed(r, _) | End::Unknown(r) => r.clone(),
        End::Done(_) => String::new(),
    };
    let _ = deps
        .store
        .finish_with(run, outcome, move |tx, _cmd| {
            if done {
                // Normally moved already when the row was bound (bind_live); kept for a row
                // that the observer bound first.
                tx.start_item_run(&sid, None)?;
                return Ok(());
            }
            if row == Row::Exited {
                if let Some(s) = tx.session(&sid)? {
                    let how = if resuming_row {
                        SessionEnd::Lost
                    } else {
                        SessionEnd::Exited
                    };
                    let done_already = s.state == SessionState::Exited
                        || (how == SessionEnd::Lost && s.state == SessionState::Lost);
                    if !done_already {
                        tx.end_session(&sid, how, &format!("start failed: {reason_text}"))?;
                    }
                }
            }
            let text = match (&notice, unknown && !shutdown) {
                (Some(n), _) => Some(n.clone()),
                (None, true) => Some(format!(
                    "{kind} {cid} ended unknown ({reason_text}); it is never retried: \
                     look at the pane"
                )),
                _ => None,
            };
            // The unknown ending has its notice above, and the item then waits for the owner.
            let own = own_dispatch
                .as_deref()
                .filter(|_| !unknown)
                .and_then(|item| {
                    herd_protocol::act::dispatch_notice(item, &cid, true, &reason_text)
                        .map(|text| (item, text))
                });
            if let Some((item, about_item)) = own {
                // One failed start is one notice. A start herd filed itself that has a
                // notice of its own (no worktree, no pane, a pane that is not herd's any
                // more) says both in the notice about its item, which names the session too.
                let event = match text {
                    Some(why) => dispatch_notice_event(item, format!("{about_item}. {why}"))
                        .subject(Subject {
                            plan: item.split_once('/').map(|(plan, _)| plan.to_string()),
                            item: Some(item.to_string()),
                            session: Some(sid.clone()),
                        }),
                    None => dispatch_notice_event(item, about_item),
                };
                tx.append_event(event)?;
            } else if let Some(text) = text {
                tx.append_event(
                    herd_store::model::EventDraft::new(herd_protocol::EventKind::NoticeRaised)
                        .subject(Subject::session(&sid))
                        .field("kind", if unknown { "unknown" } else { "start_failed" })
                        .field("text", text),
                )?;
            }
            Ok(())
        })
        .await;
}

/// The notice for a `dispatch.next` herd filed itself that was refused or failed, about its
/// item.
fn dispatch_notice_event(item: &str, text: String) -> herd_store::model::EventDraft {
    herd_store::model::EventDraft::new(herd_protocol::EventKind::NoticeRaised)
        .subject(Subject {
            plan: item.split_once('/').map(|(plan, _)| plan.to_string()),
            item: Some(item.to_string()),
            session: None,
        })
        .field("kind", "dispatch")
        .field("text", text)
}

/// Binds a started row live and, for a worker, moves its item `todo` → `running` in the
/// same transaction: data.md section 4 moves the item when "a worker session for the item
/// became `live`, whatever the status of the command that started it". A start that then
/// fails (trust, start_failed, composer_not_empty) leaves a live worker whose item runs.
///
/// `agent` is herd's agent as herdr just listed it. Its `completion_seq` is stored with the
/// binding (0 for none), so the observer counts only turns that finish after it. An agent
/// that shows `working` while it starts (a resumed one loads its conversation) is ready at
/// a rest herdr marks as completed work; that rest is the start, not a turn.
pub(crate) fn bind_live(
    tx: &mut herd_store::Tx<'_>,
    sid: &str,
    agent: &AgentInfo,
    pane: &str,
) -> herd_store::Result<()> {
    tx.bind_session(sid, &agent.terminal_id, pane, false)?;
    let completion_seq = agent
        .completion_seq
        .map_or(0, |n| i64::try_from(n).unwrap_or(i64::MAX));
    tx.note_completion(sid, completion_seq, false)?;
    tx.start_item_run(sid, None)?;
    Ok(())
}

fn env_for(h: &ExecHandle, sid: &str) -> BTreeMap<String, String> {
    let deps = &h.inner.deps;
    let mut env = BTreeMap::new();
    env.insert("HERD_SESSION".to_string(), sid.to_string());
    env.insert(
        "HERD_HOME".to_string(),
        deps.home.root().to_string_lossy().into_owned(),
    );
    let path = pane_path(&deps.herd_exe, deps.daemon_path.as_ref());
    env.insert("PATH".to_string(), path.to_string_lossy().into_owned());
    let profile = deps.profile.borrow().clone();
    if let Some(p) = &profile.profile {
        if !p.paths.artifacts_config.is_empty() {
            env.insert(
                "ARTIFACTS_CONFIG".to_string(),
                p.paths.artifacts_config.clone(),
            );
        }
    }
    env
}

/// The herdr lifetime a start asks herdr in: when herdd connected to the herdr that answers
/// (`None`: herdr is not connected). A herdr that restarts is another lifetime: it gives
/// every pane a new terminal and reuses pane ids, so nothing a start was told in one
/// lifetime names anything in the next.
#[derive(Clone, Copy)]
struct Lifetime(Option<Ms>);

impl Lifetime {
    /// The lifetime of the herdr herdd is connected to now.
    fn now(herdr: &dyn HerdrAccess) -> Lifetime {
        Lifetime(herdr.connected_since())
    }

    /// The lifetime is over, as herdd sees it: herdr is not connected, or it is connected
    /// anew. A pane id of this lifetime names nothing herd may act on any more.
    fn over(self, herdr: &dyn HerdrAccess) -> bool {
        self.0.is_none() || herdr.connected_since() != self.0
    }

    /// Whether herdr went away under a start: the one question of every ending that comes of
    /// asking herdr before the start's `agent.start` is sent ([`outage`]).
    ///
    /// herdd's connection to herdr answers it, the same one that says whether herd files a
    /// start at all: herdr went away when this lifetime is over. A request that fails says
    /// only that it failed, and herdd may learn that herdr is gone a moment after a request
    /// of the start did. So the start has herdd read herdr again and waits for one of two
    /// things. herdd loses herdr, or finds it connected anew: it went away. Or herdd reads
    /// herdr twice more in this lifetime: herdr is there, and the failure is the start's
    /// own. Twice, because the first read to finish may have been on its way before the
    /// start's request failed; the second began after it. After [`HERDD_READS`] with
    /// neither, herdd still holds herdr for connected as before, and herdr counts as there.
    async fn went_away(self, herdr: &dyn HerdrAccess) -> bool {
        self.went_away_within(herdr, HERDD_READS).await
    }

    /// [`Lifetime::went_away`], waiting `wait` at most.
    async fn went_away_within(self, herdr: &dyn HerdrAccess, wait: Duration) -> bool {
        let reads = herdr.polls();
        let before = *reads.borrow();
        let mut asked_twice = false;
        herdr.resync();
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if self.over(herdr) {
                return true;
            }
            let since = (*reads.borrow()).saturating_sub(before);
            if since >= 2 {
                return self.over(herdr);
            }
            if since == 1 && !asked_twice {
                asked_twice = true;
                herdr.resync();
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// The ending of a start that came to nothing at a question or a request of herdr's before
/// its `agent.start` was sent, when herdr went away ([`Lifetime::went_away`]): `failed`,
/// reason `herdr_unavailable`, with no notice. It is the outage and says nothing of the
/// start: no agent was started, so an item herd filed the start for is filed again when
/// herdr is back. What the start had made stays, and is among the steps: a worktree, which
/// the item's next start runs in (`check::left_by_an_outage`), and a pane, which is left as
/// it is. `None` when herdr is still there, in the same lifetime: the failure is the
/// start's own, and keeps its reason.
async fn outage(h: &ExecHandle, life: Lifetime, steps: &[Value]) -> Option<Result_> {
    life.went_away(&*h.inner.deps.herdr)
        .await
        .then(|| failed(herd_protocol::act::HERDR_UNAVAILABLE, Row::Exited, steps))
}

/// The pane herd created for this start, as herdr answered `workspace.create` or
/// `tab.create`: its id, the terminal herdr gave it, the herdr lifetime it was created in,
/// and the name and kind herd starts its agent with. herdr reuses pane ids (after a restart,
/// and for the next pane it opens once one is closed), and the owner may start an agent of
/// their own in herd's pane, so a pane id alone never makes a pane herd's: every process
/// read, `agent.start`, screen read, bind and close of the start path first asks
/// [`OwnPane::holds`].
struct OwnPane {
    pane: String,
    terminal: String,
    life: Lifetime,
    name: String,
    kind: String,
    /// Set once herd sent `agent.start` to this pane, and cleared again when herdr refused
    /// that start without launching anything. While it is unset, any agent in the pane, even
    /// one with herd's name and kind, was started by someone else.
    started: AtomicBool,
}

/// What herdr says herd's pane holds now.
enum Holds {
    /// No agent: the shell of the pane herd created.
    Nothing,
    /// The agent herd started: the pane's terminal, herd's name and kind.
    Ours(Box<AgentInfo>),
    /// After herd's `agent.start`: an agent in herd's pane, with its terminal and herd's
    /// exact name, that herdr lists with no kind yet. herdr 0.9.5 lists Codex 0.154.0 so
    /// while it starts: herd's agent, not ready.
    Starting(Box<AgentInfo>),
}

/// Why herd's pane may not be acted on now.
enum NotOurs {
    /// herdr restarted, the pane id holds another terminal or is gone, or the pane holds an
    /// agent herd did not start: never act on it again.
    Foreign(String),
    /// herdr did not answer: act on nothing now.
    Unanswered(String),
}

impl OwnPane {
    /// The pane is still the one herd created, in the same herdr lifetime and with the same
    /// terminal, and holds no agent or the one herd started. Every act of the start path
    /// follows this check, so the whole check must be answered within [`gate::FRESH`], or it
    /// is asked again: a slow answer may describe the pane as it was before its id passed to
    /// another pane or another agent started in it.
    async fn holds(&self, h: &ExecHandle, client: &Client) -> Result<Holds, NotOurs> {
        for _ in 0..gate::FRESH_TRIES {
            let t0 = std::time::Instant::now();
            let r = self.holds_once(h, client).await;
            if matches!(r, Err(NotOurs::Foreign(_))) || t0.elapsed() <= gate::FRESH {
                return r;
            }
        }
        Err(NotOurs::Unanswered(format!(
            "herdr answered about pane {} more slowly than {} ms {} times",
            self.pane,
            gate::FRESH.as_millis(),
            gate::FRESH_TRIES
        )))
    }

    /// One pass of [`OwnPane::holds`]. What the pane holds is asked by its pane and
    /// terminal ids ([`gate::agent_in_pane`]: herdr resolves names first, so an agent of the
    /// owner's elsewhere may be named like either id); only an agent in this pane, with its
    /// terminal and herd's name and kind, and only after herdr took herd's `agent.start`
    /// ([`OwnPane::started`]), is herd's. The same agent with no kind yet is herd's agent
    /// starting ([`Holds::Starting`]); a kind that shows up must be the manifest's.
    async fn holds_once(&self, h: &ExecHandle, client: &Client) -> Result<Holds, NotOurs> {
        let pane = &self.pane;
        if self.life.over(&*h.inner.deps.herdr) {
            return Err(NotOurs::Foreign(format!(
                "herdr restarted after herd created pane {pane}"
            )));
        }
        match client.pane_get(pane).await {
            Ok(p) if p.terminal_id == self.terminal => {}
            Ok(p) => {
                return Err(NotOurs::Foreign(format!(
                    "pane {pane} holds terminal {}, not the {} herd created",
                    p.terminal_id, self.terminal
                )))
            }
            Err(e) if e.is_not_found() => {
                return Err(NotOurs::Foreign(format!("pane {pane} is gone")));
            }
            Err(e) => return Err(NotOurs::Unanswered(format!("pane.get: {e}"))),
        }
        match gate::agent_in_pane(client, pane, &self.terminal).await {
            Ok(gate::InPane::Agent(a)) => {
                let herds = a.pane_id == *pane
                    && a.terminal_id == self.terminal
                    && a.name.as_deref() == Some(self.name.as_str())
                    && self.started.load(Ordering::SeqCst);
                if herds && a.agent.as_deref() == Some(self.kind.as_str()) {
                    Ok(Holds::Ours(a))
                } else if herds && gate::no_kind(&a) {
                    Ok(Holds::Starting(a))
                } else {
                    Err(NotOurs::Foreign(format!(
                        "pane {pane} holds an agent herd did not start ({:?}, kind {:?})",
                        a.name, a.agent
                    )))
                }
            }
            Ok(gate::InPane::Empty) => Ok(Holds::Nothing),
            Err(why) => Err(NotOurs::Unanswered(why)),
        }
    }

    /// Before `agent.start`: the pane holds no agent at all. An agent there, even one with
    /// herd's name, was started by someone else.
    async fn empty(&self, h: &ExecHandle, client: &Client) -> Result<(), NotOurs> {
        match self.holds(h, client).await? {
            Holds::Nothing => Ok(()),
            Holds::Ours(_) | Holds::Starting(_) => Err(NotOurs::Foreign(format!(
                "pane {} holds an agent herd did not start yet",
                self.pane
            ))),
        }
    }

    /// Closes the pane, and only while it is still herd's ([`OwnPane::holds`]). Otherwise
    /// the pane is left alone.
    async fn close(&self, h: &ExecHandle, client: &Client) {
        if self.holds(h, client).await.is_ok() {
            let _ = client.pane_close(&self.pane).await;
        }
    }
}

/// The branch of a worker's worktree when herd makes it: the item's, else
/// `[git].branch_template` rendered for the item (and recorded on it).
///
/// The write names the start (`cmd`) as its cause. It is herd's own act in that start and
/// not a change someone made to the item: when the start then meets a herdr outage, the
/// dispatch rule passes the write over (`dispatch::readiness`), so the item is still one a
/// watched merge led to.
async fn worker_branch(
    h: &ExecHandle,
    cmd: &str,
    s: &herd_store::model::Session,
    pt: &herd_profile::files::ProfileToml,
) -> Result<WtWant, String> {
    let deps = &h.inner.deps;
    let Some(item_id) = s.item_id.clone() else {
        return Err("herd makes worktrees for a worker of an item only".into());
    };
    let it = item_id.clone();
    let item = deps
        .store
        .read(move |v| v.item(&it))
        .await
        .ok()
        .flatten()
        .ok_or_else(|| format!("no item {item_id}"))?;
    let repo = item
        .repo
        .clone()
        .ok_or_else(|| format!("item {item_id} names no repository"))?;
    let branch = match &item.branch {
        Some(b) => b.clone(),
        None => {
            let b = template::render_branch(
                &pt.git.branch_template,
                &pt.git.user,
                item.ticket.as_deref(),
                &item.key,
                template::branch_title(&item.title, &item.key, &item.extra.to_value()),
                &item.plan_id,
            )?;
            let (it, b2) = (item_id.clone(), b.clone());
            deps.store
                .write(Origin::herdd().caused_by(cmd), move |tx| {
                    tx.set_item(
                        &it,
                        ItemPatch {
                            branch: Some(Some(b2)),
                            ..ItemPatch::default()
                        },
                    )
                })
                .await
                .map_err(|e| e.to_string())?;
            b
        }
    };
    Ok(WtWant {
        repo,
        branch,
        existing: false,
    })
}

/// `wt`'s path, checked: absolute, a folder under `[paths].worktrees_root` once links are
/// resolved, and nothing in it that a shell line or a typed prompt could misread.
fn worktree_path(p: &Path, root: &str) -> Result<String, String> {
    let c = harness::canonical(p)
        .map_err(|_| format!("wt named {} which is not there", p.display()))?;
    let r = harness::canonical(Path::new(root))
        .map_err(|_| format!("worktrees_root {root} is not there"))?;
    let under = c.starts_with(&format!("{}/", r.trim_end_matches('/')));
    let plain = !c
        .chars()
        .any(|ch| ch.is_control() || ch == '"' || ch == '\\');
    if !under || !plain || !Path::new(&c).is_dir() {
        return Err(format!("wt named {c}, which is not a folder under {root}"));
    }
    Ok(c)
}

/// A start whose worktree could not be made: the row ends and a notice says why.
fn worktree_failed(sid: &str, why: &str, steps: &[Value]) -> Result_ {
    Result_ {
        end: End::Failed("worktree".into(), json!({ "steps": steps, "why": why })),
        row: Row::Exited,
        notice: Some(format!("session {sid}: no worktree: {why}")),
    }
}

/// The pane is not herd's any more: nothing more is sent to it, and the row ends.
fn left_alone(sid: &str, why: &str, steps: &[Value]) -> Result_ {
    let mut r = failed("pane_lost", Row::Exited, steps);
    r.notice = Some(format!(
        "session {sid}: {why}; herd sends nothing more to that pane"
    ));
    r
}

/// The pane stopped being herd's before `agent.start` was sent to it. When that is because
/// herdr went away, it is the outage ([`outage`]): a herdr that restarted gives the pane
/// another terminal or none, which reads like a pane the owner took. For any other cause
/// the pane is left alone ([`left_alone`]).
async fn lost_unstarted(
    h: &ExecHandle,
    own: &OwnPane,
    sid: &str,
    why: &str,
    steps: &[Value],
) -> Result_ {
    match outage(h, own.life, steps).await {
        Some(r) => r,
        None => left_alone(sid, why, steps),
    }
}

/// herdr refused a request for the start's pane, or gave no answer to it, and is still
/// there ([`outage`] said so): a request herdr took and never answered ends the command
/// `unknown`, one that never left ends it as the outage does, and a refusal is a
/// `herdr_error`.
fn herdr_failure(e: &herdr_client::Error, steps: &[Value]) -> Result_ {
    if e.is_outcome_unknown() {
        Result_ {
            end: End::Unknown(format!("no answer from herdr: {e}")),
            row: Row::Keep,
            notice: None,
        }
    } else if matches!(e, herdr_client::Error::Connect { .. }) {
        failed("herdr_unavailable", Row::Exited, steps)
    } else {
        failed("herdr_error", Row::Exited, steps)
    }
}

/// The start steps on the row `sid` (it is `starting`): with `rendered`, a new start whose
/// first prompt is typed through the gate; with None, a resume (harness.md section 3,
/// "Resuming": the resume arguments, no prompt), as `session.restart` runs it. `cmd` is the
/// command that runs them.
pub(crate) async fn steps_of(
    h: &ExecHandle,
    cmd: &str,
    sid: &str,
    role: Role,
    rendered: Option<&str>,
    want: Option<WtWant>,
    steps: &mut Vec<Value>,
) -> Result_ {
    let deps = &h.inner.deps;
    let profile = deps.profile.borrow().clone();
    let id = sid.to_string();
    let Ok(Some(s)) = deps.store.read(move |v| v.session(&id)).await else {
        return failed("session_row", Row::Keep, steps);
    };
    let Some(manifest) = profile.manifests.get(&s.harness).cloned() else {
        return failed("manifest", Row::Exited, steps);
    };
    let Some(pt) = profile.profile.clone() else {
        return failed("no_profile", Row::Exited, steps);
    };
    // 2. Working directory: a worktree `wt` makes for a PR session, for a worker when herd
    // makes branches (`git.create = "herd"`), and for a start whose manifest starts in the
    // worktree; the
    // row's worktree when it has one (a restart); else `worker_cwd`.
    let herd_makes = manifest.launch.cwd == CwdMode::Worktree
        || (pt.git.create == "herd" && role == Role::Worker);
    // herdr is asked first, before anything this start leaves behind: a start that makes its
    // worktree (and records the branch on its item) and only then finds herdr gone leaves a
    // worktree with no session. So the connection is there before the worktree step, and a
    // start that will make a worktree also proves it with one request that changes nothing.
    // herdr can still go away after that answer, at any question or request from here to
    // `agent.start`: while `wt` works, while the pane is made, while herd waits for its
    // shell, at the last check of the pane. Each of those endings asks the one question
    // (`outage`), and none costs the item its start: the worktree and the branch stay, the
    // next start of the item runs in that worktree (`check::left_by_an_outage`), and the
    // branch is no change of the item (`worker_branch`). Never change anything in a herdr
    // another instance acts on.
    if deps.herdr.readonly() {
        return failed("herdr_readonly", Row::Exited, steps);
    }
    let Some(client) = deps.herdr.client() else {
        return failed(herd_protocol::act::HERDR_UNAVAILABLE, Row::Exited, steps);
    };
    let makes_worktree = want.is_some() || (herd_makes && s.worktree.is_none());
    if makes_worktree && client.ping().await.is_err() {
        // Whatever the error, nothing was asked of herdr but an answer.
        return failed(herd_protocol::act::HERDR_UNAVAILABLE, Row::Exited, steps);
    }
    let want = match want {
        Some(w) => Some(w),
        None if herd_makes && s.worktree.is_none() => match worker_branch(h, cmd, &s, &pt).await {
            Ok(w) => Some(w),
            Err(why) => return worktree_failed(sid, &why, steps),
        },
        None => None,
    };
    let cwd = match want {
        Some(w) => {
            let wt = deps.worktrees.clone();
            let w2 = w.clone();
            let made =
                tokio::task::spawn_blocking(move || wt.create(&w2.repo, &w2.branch, w2.existing))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r);
            let path = match made.and_then(|p| worktree_path(&p, &pt.paths.worktrees_root)) {
                Ok(p) => p,
                Err(why) => return worktree_failed(sid, &why, steps),
            };
            let (sid2, p2) = (sid.to_string(), path.clone());
            let _ = deps
                .store
                .write(Origin::herdd(), move |tx| {
                    tx.update_session(
                        &sid2,
                        SessionPatch {
                            cwd: Some(Some(p2.clone())),
                            worktree: Some(Some(p2)),
                            ..SessionPatch::default()
                        },
                        "worktree",
                    )
                })
                .await;
            steps.push(json!("worktree"));
            path
        }
        None => {
            let from_row = s
                .worktree
                .as_deref()
                .and_then(|w| harness::canonical(Path::new(w)).ok())
                .filter(|p| Path::new(p).is_dir());
            match from_row {
                Some(p) => p,
                None if herd_makes => {
                    return worktree_failed(sid, "the row's worktree is gone", steps)
                }
                // A routine's folder, resolved: it must still lie under a [paths] root.
                None if role == Role::Routine => {
                    let roots = [
                        pt.paths.repos_root.as_str(),
                        pt.paths.worktrees_root.as_str(),
                        pt.paths.worker_cwd(),
                    ];
                    let resolved = s
                        .cwd
                        .as_deref()
                        .and_then(|c| harness::canonical(Path::new(c)).ok())
                        .filter(|c| Path::new(c).is_dir())
                        .filter(|c| {
                            roots.iter().filter(|r| !r.is_empty()).any(|r| {
                                harness::canonical(Path::new(r))
                                    .is_ok_and(|r| Path::new(c).starts_with(r))
                            })
                        });
                    match resolved {
                        Some(c) => c,
                        None => return failed("cwd", Row::Exited, steps),
                    }
                }
                None => match harness::canonical(Path::new(pt.paths.worker_cwd())) {
                    Ok(c) => c,
                    Err(_) => return failed("cwd", Row::Exited, steps),
                },
            }
        }
    };
    steps.push(json!("cwd"));
    // 2a. In a dim or dark lane, a harness with a sandbox starts inside it (profile.md
    // section 5, "Sandbox"): its settings for this start, and the token for its environment.
    // What herd can't prepare fails the start here, before any pane.
    let sandbox = match crate::sandbox::prepare(h, &s, &manifest, &cwd).await {
        Ok(sb) => sb,
        Err(refused) => {
            let mut r = failed("sandbox", Row::Exited, steps);
            r.notice = Some(refused.notice(sid, &s.harness));
            return r;
        }
    };
    if let Some(sb) = &sandbox {
        let mut step = json!({ "lane": sb.lane, "light": sb.light.as_str() });
        if sb.kept {
            step["kept"] = json!(true);
        }
        steps.push(json!({ "sandbox": step }));
    }
    // A PR session's prompt names the worktree `wt` just named.
    let filled: Option<String> = rendered.map(|r| r.replace(template::WORKTREE_MARK, &cwd));
    let rendered = filled.as_deref();
    // 3. Contract, prompt file, Claude plugin.
    let (sid2, harness2, name2, plan2, item2) = (
        s.id.clone(),
        s.harness.clone(),
        s.name.clone().unwrap_or_default(),
        s.plan_id.clone(),
        s.item_id.clone(),
    );
    let mut ctx = match deps
        .store
        .read(move |v| {
            Ok::<_, herd_store::Error>(contract_ctx(
                v,
                &sid2,
                &harness2,
                role,
                &name2,
                plan2.as_deref(),
                item2.as_deref(),
            ))
        })
        .await
    {
        Ok(c) => c,
        Err(_) => return failed("render", Row::Exited, steps),
    };
    ctx.harness_session = s.harness_session_id.clone();
    let contract = match template::render_contract(&profile.templates, &manifest, &pt, &ctx) {
        Ok(c) => c,
        Err(_) => return failed("render", Row::Exited, steps),
    };
    let home = &deps.home;
    let contract_file = home.contract_file(sid);
    let prompt_file = home.prompt_file(sid);
    if write_private(&contract_file, &contract).is_err()
        || rendered.is_some_and(|r| write_private(&prompt_file, r).is_err())
    {
        return failed("render", Row::Exited, steps);
    }
    let integration = home.integration_dir(&s.harness);
    if manifest.hooks.dialect == Dialect::ClaudeJson {
        let files =
            match harness::dialect::claude_plugin_files(&deps.herd_exe, manifest.wake.deliver) {
                Ok(f) => f,
                Err(_) => return failed("render", Row::Exited, steps),
            };
        for (rel, text) in files {
            let path = integration.join(rel);
            if let Some(d) = path.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if std::fs::write(&path, text).is_err() {
                return failed("render", Row::Exited, steps);
            }
        }
    } else if manifest.hooks.dialect == Dialect::PiExtension {
        // herd's own Pi extension, word for word, and herd.json naming the
        // absolute herd binary it asks and whether it runs herd's waiter; passed with
        // `-e {integration_dir}/herd.ts`.
        let files =
            match harness::dialect::pi_extension_files(&deps.herd_exe, manifest.wake.deliver) {
                Ok(f) => f,
                Err(_) => return failed("render", Row::Exited, steps),
            };
        let _ = std::fs::create_dir_all(&integration);
        for (rel, text) in files {
            if write_private(&integration.join(rel), &text).is_err() {
                return failed("render", Row::Exited, steps);
            }
        }
    } else {
        let _ = std::fs::create_dir_all(&integration);
    }
    let _ = std::fs::create_dir_all(home.spool_dir());
    steps.push(json!("render"));
    // 4. A pane with env, where the layout puts it (`layout`): a split of a pane of herd's
    // in the plan's tab, else a new tab or workspace of herd's. Only workspaces, tabs and
    // panes herd created in this herdr lifetime are ever named: the owner may have a
    // workspace or tab with the same label, and herd never adds to it.
    let mut env = env_for(h, sid);
    // The token reaches the session only through its pane's environment, and a harness
    // herd starts inside srt finds its launcher first on the pane's `PATH`.
    if let Some(sb) = &sandbox {
        sb.env(home, &mut env);
    }
    // The pane is asked for in the lifetime herdd holds now, and of no herdr herdd has lost
    // since the start began (while `wt` worked, say).
    let life = Lifetime::now(&*deps.herdr);
    if life.over(&*deps.herdr) {
        return failed(herd_protocol::act::HERDR_UNAVAILABLE, Row::Exited, steps);
    }
    let name = s.name.clone().unwrap_or_default();
    let made = match panes::make_pane(h, &client, &s, role, &cwd, &env).await {
        Ok(m) => m,
        Err(why) => {
            if let Some(r) = outage(h, life, steps).await {
                return r;
            }
            match why {
                PlaceErr::Herdr(e) => return herdr_failure(&e, steps),
                PlaceErr::Placement(why) => {
                    let mut r = failed("placement", Row::Exited, steps);
                    r.notice = Some(format!("session {sid}: herd made no pane: {why}"));
                    return r;
                }
            }
        }
    };
    let (pane, terminal, label) = (made.pane, made.terminal, made.label);
    // Until this start ends, other starts may split this pane too.
    let _starting = panes::Starting::new(h, &pane);
    steps.push(json!({ "pane": pane }));
    let own = OwnPane {
        pane: pane.clone(),
        terminal: terminal.clone(),
        life,
        name: name.clone(),
        kind: manifest.herdr_kind.clone(),
        started: AtomicBool::new(false),
    };
    // The row records the pane herd created for it in this herdr lifetime, and its terminal:
    // if the start gets no answer, observation binds the row only to an agent in this pane
    // and terminal (order 3), never to an agent elsewhere that has the same name.
    let (sid_p, pane_p, term_p) = (sid.to_string(), pane.clone(), terminal.clone());
    if deps
        .store
        .write(Origin::herdd(), move |tx| {
            tx.place_session(&sid_p, &pane_p, &term_p, "pane created for the start")
                .map(drop)
        })
        .await
        .is_err()
    {
        own.close(h, &client).await;
        return failed("bind", Row::Exited, steps);
    }
    // 4a. The shell is in the foreground, asked only while the pane is the one herd
    // created and holds no agent.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut named = false;
    loop {
        match own.empty(h, &client).await {
            Ok(()) => {
                // The pane's name in herdr ("<Plan> · planner", "PR <key> · …"), given once,
                // right after a check that the pane is still the one herd created.
                if !named {
                    named = true;
                    let _ = client.pane_rename(&pane, Some(&label)).await;
                }
                if let Ok(pi) = client.pane_process_info(&pane).await {
                    if pi.foreground_is_shell() {
                        break;
                    }
                }
            }
            Err(NotOurs::Foreign(why)) => return lost_unstarted(h, &own, sid, &why, steps).await,
            Err(NotOurs::Unanswered(_)) => {}
        }
        if tokio::time::Instant::now() >= deadline {
            // No shell was seen in time: herdr answered nothing about one, or no shell came
            // up in the pane.
            if let Some(r) = outage(h, life, steps).await {
                return r;
            }
            own.close(h, &client).await;
            return failed("no_shell", Row::Exited, steps);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    steps.push(json!("shell"));
    // 5. agent.start with the manifest argv.
    let canon = |p: &Path| harness::canonical(p).ok();
    let vars = Vars {
        name: Some(name.clone()),
        herd_session: Some(sid.to_string()),
        harness_session: s.harness_session_id.clone(),
        // A resume by path only with the session file there (harness.md section 3,
        // `resume_needs_file`): Pi gives an unwritten path a fresh id.
        harness_session_path: s
            .harness_session_path
            .clone()
            .filter(|p| Path::new(p).is_file()),
        contract_file: canon(&contract_file),
        prompt_file: canon(&prompt_file),
        prompt: None,
        integration_dir: canon(&integration),
        herd_home: canon(&home.root()),
        socket: canon(&home.socket()),
        spool_dir: canon(&home.spool_dir()),
        git_common_dir: None,
        model: s.model.clone(),
        cwd: Some(cwd.clone()),
        // srt reads its settings from the launcher; the harness's own arguments are a lit
        // start's.
        sandbox_file: sandbox
            .as_ref()
            .filter(|sb| sb.srt.is_none())
            .map(|sb| sb.file.clone()),
    };
    let perm = s
        .perm
        .as_deref()
        .and_then(|p| herd_protocol::PermMode::parse(p).ok())
        .unwrap_or(herd_protocol::PermMode::Ask);
    let argv = match rendered {
        Some(_) => manifest.start_args(role, perm, &vars),
        None => manifest.resume_args(role, perm, &vars),
    };
    let args = match argv {
        Ok(a) => a,
        Err(_) => {
            own.close(h, &client).await;
            return failed("argv", Row::Exited, steps);
        }
    };
    let ready_ms = manifest.launch.ready_timeout_ms;
    let start_client = Client::with_config(
        client.socket_path().to_path_buf(),
        ClientConfig {
            request_timeout: Duration::from_millis(ready_ms + 2000),
            ..client.config().clone()
        },
    );
    // Right before `agent.start`: the pane is still the one herd created, with its shell.
    match own.empty(h, &client).await {
        Ok(()) => {}
        Err(NotOurs::Foreign(why)) => return lost_unstarted(h, &own, sid, &why, steps).await,
        Err(NotOurs::Unanswered(_)) => {
            if let Some(r) = outage(h, life, steps).await {
                return r;
            }
            own.close(h, &client).await;
            return failed("herdr_error", Row::Exited, steps);
        }
    }
    let t0 = tokio::time::Instant::now();
    let ready_deadline = t0 + Duration::from_millis(ready_ms);
    // herdr answered `agent_pane_busy` for a pane herd had just created while the shell's
    // start-up files still ran (live check of 29 Nov, two starts in a row; a start a few
    // seconds later took). That refusal launches nothing, so herd asks again for a short
    // while, each time only while the pane is still herd's and holds no agent.
    let busy_until = t0 + PANE_BUSY_RETRY;
    let started = loop {
        own.started.store(true, Ordering::SeqCst);
        let r = start_client
            .agent_start(&AgentStartParams {
                name: name.clone(),
                kind: manifest.herdr_kind.clone(),
                pane_id: pane.clone(),
                args: args.clone(),
                timeout_ms: Some(ready_ms),
            })
            .await;
        let busy =
            matches!(&r, Err(herdr_client::Error::Api(a)) if a.code == ErrorCode::AgentPaneBusy);
        if !busy || tokio::time::Instant::now() >= busy_until {
            break r;
        }
        own.started.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(300)).await;
        // herd asks again only after herdr has said the pane is still herd's and holds no
        // agent. Anything else ends the asking, an unanswered question included: herd never
        // sends a second `agent.start` on a guess. herdr went away meanwhile: the refusal
        // launched nothing and herd can ask no more, which is the outage ([`outage`]).
        // Otherwise the refusal stands, and the failed start's read below leaves alone
        // whatever agent is in the pane now.
        if own.empty(h, &client).await.is_err() {
            if let Some(r) = outage(h, life, steps).await {
                return r;
            }
            break r;
        }
    };
    match started {
        Ok(_) => {}
        Err(e) if e.is_outcome_unknown() => {
            return Result_ {
                end: End::Unknown(format!("agent.start: no answer ({e})")),
                row: Row::Keep,
                notice: None,
            }
        }
        Err(herdr_client::Error::Connect { .. }) => {
            return failed("herdr_unavailable", Row::Exited, steps);
        }
        Err(e) => {
            let code = e.code().map(|c| c.to_string()).unwrap_or_default();
            // herdr refused the start itself (`agent_name_taken`, `agent_pane_busy`, ...): it
            // launched nothing, so whatever agent the pane holds was started by someone else,
            // even with herd's name. Only `agent_not_ready` and `timeout` come after a launch,
            // and an answer herd could not read means the request ran.
            let launched = match &e {
                herdr_client::Error::Api(a) => {
                    matches!(a.code, ErrorCode::AgentNotReady | ErrorCode::Timeout)
                }
                herdr_client::Error::RequestTooLarge { .. } => false,
                _ => true,
            };
            if !launched {
                own.started.store(false, Ordering::SeqCst);
            }
            steps.push(json!({ "agent.start": code }));
            return failed_start_read(h, &client, &s, &own, &code, steps).await;
        }
    }
    steps.push(json!("agent.start"));
    // 5a. Readiness, asked of herd's own pane ([`OwnPane::holds`]): an agent elsewhere with
    // the same name (the owner's), another agent in herd's pane, or another pane under the
    // same id is never taken for the one herd started.
    let agent = loop {
        match own.holds(h, &client).await {
            Ok(Holds::Ours(a)) => {
                // Idle and done are one resting state (the one mapping, gate::session_status).
                let resting = gate::session_status(&a.agent_status).is_resting();
                if !a.launch_pending && resting {
                    break a;
                }
            }
            // herd's agent with no kind yet: starting, keep asking.
            Ok(Holds::Nothing | Holds::Starting(_)) | Err(NotOurs::Unanswered(_)) => {}
            Err(NotOurs::Foreign(why)) => return left_alone(sid, &why, steps),
        }
        if tokio::time::Instant::now() >= ready_deadline {
            return failed_start_read(h, &client, &s, &own, "not_ready", steps).await;
        }
        tokio::time::sleep(deps.timings.readiness_poll).await;
    };
    // The argv in the pane is the one asked for, read only while the pane still holds
    // herd's agent.
    match own.holds(h, &client).await {
        Ok(Holds::Ours(_)) => {}
        Err(NotOurs::Foreign(why)) => return left_alone(sid, &why, steps),
        _ => return failed_start_read(h, &client, &s, &own, "not_ready", steps).await,
    }
    // Pi (node) renames its process, so herdr reads its `argv0` and no argv at all (live
    // check, 29 Nov). For a manifest whose own extension reports the start (`pi_extension`),
    // `argv0` alone passes; the extension loads only through herd's `-e`, and
    // it refuses every tool call it cannot ask herdd about.
    // A harness herd starts inside srt shows srt in front, running herd's launcher's argv
    // (profile.md section 5, "Sandbox").
    let base_of = |a0: &str| a0.rsplit('/').next().unwrap_or(a0).to_string();
    let srt = sandbox.as_ref().and_then(|sb| sb.srt.as_ref());
    let mut argv_unread = false;
    let argv_ok = match client.pane_process_info(&pane).await {
        Ok(pi) => match pi.foreground_group_leader() {
            Some(e) => match (&e.argv, &e.argv0) {
                (Some(argv), _) if srt.is_some() => srt.is_some_and(|l| l.matches(argv, &args)),
                (Some(argv), _) => manifest.argv_matches(argv, &args),
                (None, Some(_)) if srt.is_some() => false,
                (None, Some(a0)) if manifest.hooks.dialect == Dialect::PiExtension => {
                    argv_unread = true;
                    base_of(a0) == manifest.executable()
                }
                _ => false,
            },
            None => false,
        },
        Err(_) => false,
    };
    if argv_unread {
        steps.push(json!({ "argv": "unreadable" }));
    }
    if !argv_ok && srt.is_some() {
        own.close(h, &client).await;
        let mut r = failed("sandbox", Row::Exited, steps);
        r.notice = Some(format!(
            "session {sid}: not started: the pane's shell ran a {} other than herd's \
             launcher, so it ran outside srt. Put ${} first on PATH in your shell's start-up \
             file (profile.md section 5, \"Sandbox\"). herd closed the pane",
            manifest.executable(),
            crate::sandbox::BIN_ENV
        ));
        return r;
    }
    if !argv_ok {
        own.close(h, &client).await;
        let mut r = failed("argv_mismatch", Row::Exited, steps);
        r.notice = Some(format!(
            "session {sid}: the pane did not run the argv herd asked for; the pane was closed"
        ));
        return r;
    }
    steps.push(json!("ready"));
    // 7. Bind, with the status read just above as the row's first: the observer leaves a row
    // alone while its start runs, so the first prompt's turn is then a change from resting to
    // `working` (`session.status`), whether or not the observer polled in between.
    let (sid3, bound, pane3) = (sid.to_string(), agent, pane.clone());
    if deps
        .store
        .write(Origin::herdd(), move |tx| {
            bind_live(tx, &sid3, &bound, &pane3)?;
            if tx
                .session(&sid3)?
                .is_some_and(|s| s.status == SessionStatus::Unknown)
            {
                let status = gate::session_status(&bound.agent_status);
                tx.set_session_status(&sid3, status, None, None)?;
            }
            Ok::<(), herd_store::Error>(())
        })
        .await
        .is_err()
    {
        return failed("bind", Row::Keep, steps);
    }
    steps.push(json!("bound"));
    // A resume types no prompt: the conversation goes on where it was.
    let Some(rendered) = rendered else {
        return Result_ {
            end: End::Done(json!({
                "session": sid,
                "name": name,
                "pane": pane,
                "harness": s.harness,
                "harness_session": s.harness_session_id,
                "prompt_started": false,
                "resumed": true,
                "steps": steps.clone(),
            })),
            row: Row::Keep,
            notice: None,
        };
    };
    // T. The first prompt under the gate, held until the readiness deadline; one typing
    // step per session at a time (T4).
    let lock = h.session_lock(sid);
    let _typing = lock.lock().await;
    loop {
        let id = sid.to_string();
        let Ok(Some(row)) = deps.store.read(move |v| v.session(&id)).await else {
            return failed("session_row", Row::Keep, steps);
        };
        let held = match gate::precheck(h, &row).await {
            Pre::Refused(r) => {
                let mut f = failed(&r, Row::Keep, steps);
                f.notice = Some(format!("session {sid}: {r}; nothing was typed"));
                return f;
            }
            Pre::Held(r) => Some(r),
            Pre::Ready { .. } => match gate::type_once(h, &row, rendered).await {
                Typed::Typed => None,
                Typed::Held(r) => Some(r),
                Typed::Unknown(r) => {
                    return Result_ {
                        end: End::Unknown(r),
                        row: Row::Keep,
                        notice: None,
                    }
                }
            },
        };
        match held {
            None => break,
            Some(why) => {
                if tokio::time::Instant::now() >= ready_deadline {
                    // The reason names what held the prompt last: the composer only when
                    // the composer did (live smoke, second run: a grace hold was reported
                    // as `composer_not_empty`).
                    let mut f = failed(held_reason(&why), Row::Keep, steps);
                    f.notice = Some(format!(
                        "session {sid}: the first prompt was not typed ({why}); the session is \
                         live: close it or type yourself"
                    ));
                    return f;
                }
                tokio::time::sleep(deps.timings.readiness_poll).await;
            }
        }
    }
    steps.push(json!("typed"));
    Result_ {
        end: End::Done(json!({
            "session": sid,
            "name": name,
            "pane": pane,
            "harness": s.harness,
            "harness_session": s.harness_session_id,
            "prompt_started": true,
            "steps": steps.clone(),
        })),
        row: Row::Keep,
        notice: None,
    }
}

/// The failure reason of a first prompt still held at the readiness deadline.
fn held_reason(why: &str) -> &'static str {
    if why.starts_with("composer") {
        "composer_not_empty"
    } else if why == gate::NOT_CURRENT || why.starts_with("herdr is not connected") {
        "herdr_not_settled"
    } else if why.starts_with("status is") {
        "not_resting"
    } else {
        "prompt_held"
    }
}

/// After `agent_not_ready`, `timeout`, another refusal of `agent.start` (such as
/// `agent_name_taken`) or a readiness timeout: read herd's pane and decide. Every step asks
/// [`OwnPane::holds`] first: the agent is taken only in the pane herd created, with its
/// terminal, in the same herdr lifetime, with herd's name and kind. An agent of the same
/// name elsewhere (the owner's, when the name was taken) is never bound to the row; another
/// agent in herd's pane, or another pane under herd's pane id, is neither read nor closed.
/// After a refusal that launched nothing (any code but `agent_not_ready` and `timeout`), every
/// agent in herd's pane is another agent, even one with herd's name, with or without a kind.
async fn failed_start_read(
    h: &ExecHandle,
    client: &Client,
    row: &herd_store::model::Session,
    own: &OwnPane,
    code: &str,
    steps: &[Value],
) -> Result_ {
    let deps = &h.inner.deps;
    let (sid, harness, pane) = (row.id.as_str(), row.harness.as_str(), own.pane.as_str());
    let start_failed = |row: Row| {
        let mut r = failed("start_failed", row, steps);
        r.end = End::Failed(
            "start_failed".into(),
            json!({ "steps": steps, "herdr": code }),
        );
        r
    };
    let not_ours = |why: NotOurs| match why {
        NotOurs::Foreign(why) => {
            let mut r = start_failed(Row::Exited);
            r.notice = Some(format!(
                "session {sid}: the start failed ({code}) and {why}; herd sends nothing more \
                 to that pane"
            ));
            r
        }
        // Nothing is known about the pane: the row stays `starting`, observation binds it
        // only to herd's agent in herd's pane and terminal (order 3) or ends it `lost`.
        NotOurs::Unanswered(why) => Result_ {
            end: End::Unknown(format!(
                "the start failed ({code}) and herdr did not answer about pane {pane}: {why}"
            )),
            row: Row::Keep,
            notice: None,
        },
    };
    // herd's agent with no kind yet is herd's agent, still starting: listed.
    let listed = match own.holds(h, client).await {
        Ok(Holds::Ours(a) | Holds::Starting(a)) => Some(a),
        Ok(Holds::Nothing) => None,
        Err(why) => return not_ours(why),
    };
    let version = match &row.harness_version {
        Some(v) => Some(v.clone()),
        None => gate::probe_version(deps, harness).await,
    };
    // A later version that runs on the tested version's checks (`[probe].newer`) is read
    // with that version's start-dialog patterns too.
    let version = version.map(|v| {
        let profile = deps.profile.borrow();
        profile
            .manifests
            .get(harness)
            .and_then(|m| check::checks_version(m, &*deps.composer, harness, &v))
            .unwrap_or(v)
    });
    let mut dialog = None;
    if let Some(v) = &version {
        for (format, kind) in [
            (ReadFormat::Ansi, ReadKind::VisibleAnsi),
            (ReadFormat::Text, ReadKind::Visible),
        ] {
            // Right before each read: still herd's pane, holding what it held.
            match own.holds(h, client).await {
                Ok(Holds::Ours(_) | Holds::Starting(_)) if listed.is_some() => {}
                Ok(Holds::Nothing) if listed.is_none() => {}
                Ok(_) => break,
                Err(why) => return not_ours(why),
            }
            let read = client
                .pane_read(&PaneReadParams {
                    pane_id: pane.to_string(),
                    source: ReadSource::Visible,
                    lines: None,
                    format: format.clone(),
                    strip_ansi: format == ReadFormat::Text,
                })
                .await;
            if let Ok(r) = read {
                if let Some(d) = deps
                    .composer
                    .start_dialog(harness, v, &Read::new(kind, &r.text))
                {
                    dialog = Some(d);
                    break;
                }
            }
        }
    }
    let bind = |agent: Box<AgentInfo>| {
        let (s, p) = (sid.to_string(), pane.to_string());
        deps.store
            .write(Origin::herdd(), move |tx| bind_live(tx, &s, &agent, &p))
    };
    let dialog = dialog.map(|d| matches!(d, StartDialog::Trust));
    match (dialog, listed) {
        (Some(true), Some(a)) => {
            let _ = bind(a).await;
            let mut r = failed("trust", Row::Keep, steps);
            r.notice = Some(format!(
                "session {sid}: the trust dialog is the owner's: answer it in the pane or close \
                 the session"
            ));
            r
        }
        (Some(true), None) => {
            own.close(h, client).await;
            failed("trust", Row::Exited, steps)
        }
        (_, Some(a)) => {
            let _ = bind(a).await;
            let mut r = start_failed(Row::Keep);
            r.notice = Some(format!(
                "session {sid}: the start failed ({code}) and the agent is still listed; look at \
                 the pane"
            ));
            r
        }
        (_, None) => {
            own.close(h, client).await;
            start_failed(Row::Exited)
        }
    }
}

/// `<dir of the herd binary>:<herdd's own PATH>`, the `PATH` of every pane herd starts and
/// of a command rule's program.
pub(crate) fn pane_path(
    herd_exe: &Path,
    daemon_path: Option<&std::ffi::OsString>,
) -> std::ffi::OsString {
    let mut path = herd_exe
        .parent()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(dp) = daemon_path {
        let dp = dp.to_string_lossy();
        if !dp.is_empty() {
            if !path.is_empty() {
                path.push(':');
            }
            path.push_str(&dp);
        }
    }
    path.into()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use herd_protocol::Ms;
    use herdr_client::{AgentInfo, Client};
    use tokio::sync::watch;

    use super::{held_reason, Lifetime};
    use crate::{gate, HerdrAccess};

    /// herdd's connection to herdr as a test sets it: the lifetime it holds, the reads it
    /// has finished, and how often it was asked to read again.
    struct Conn {
        since: Mutex<Option<Ms>>,
        reads: watch::Sender<u64>,
        asked: AtomicUsize,
    }

    impl Conn {
        fn connected(since: Ms) -> Arc<Conn> {
            Arc::new(Conn {
                since: Mutex::new(Some(since)),
                reads: watch::channel(0).0,
                asked: AtomicUsize::new(0),
            })
        }
        fn set(&self, since: Option<Ms>) {
            *self.since.lock().unwrap() = since;
        }
        fn read(&self) {
            self.reads.send_modify(|n| *n += 1);
        }
        /// Runs `then` on the connection after `after`, as herdd does a moment later.
        fn later(self: &Arc<Self>, after: Duration, then: impl FnOnce(&Conn) + Send + 'static) {
            let conn = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                then(&conn);
            });
        }
    }

    impl HerdrAccess for Conn {
        fn client(&self) -> Option<Client> {
            None
        }
        fn agents(&self) -> Arc<Vec<AgentInfo>> {
            Arc::new(Vec::new())
        }
        fn polls(&self) -> watch::Receiver<u64> {
            self.reads.subscribe()
        }
        fn resync(&self) {
            self.asked.fetch_add(1, Ordering::SeqCst);
        }
        fn readonly(&self) -> bool {
            false
        }
        fn settled(&self) -> bool {
            true
        }
        fn connected_since(&self) -> Option<Ms> {
            *self.since.lock().unwrap()
        }
    }

    const SOON: Duration = Duration::from_millis(150);
    const LONG: Duration = Duration::from_secs(30);

    /// The mistake this catches: deciding on what herdd knows at the moment a request of the
    /// start fails. herdd learns that herdr is gone a moment later, and a start that had
    /// looked only once ended with a reason of its own (`herdr_error`), which cost the item
    /// its start. The start asks herdd to read herdr again and waits for what it finds.
    #[tokio::test]
    async fn herdr_that_herdd_loses_a_moment_after_the_request_failed_went_away() {
        for lost in [None, Some(9)] {
            let conn = Conn::connected(5);
            let life = Lifetime::now(&*conn);
            assert!(!life.over(&*conn));
            // Not connected any more, or connected anew: a restart.
            conn.later(SOON, move |c| c.set(lost));
            assert!(life.went_away_within(&*conn, LONG).await, "{lost:?}");
            assert_eq!(conn.asked.load(Ordering::SeqCst), 1, "{lost:?}");
        }
    }

    /// herdr is there when herdd has read it twice more in the same lifetime, and the start
    /// asks for each of those reads. The mistake this catches: taking one read for enough.
    /// The first read to finish may have begun before the start's request failed, and says
    /// nothing of the herdr that then went away.
    #[tokio::test]
    async fn herdr_that_herdd_reads_twice_more_in_the_same_lifetime_is_there() {
        let conn = Conn::connected(5);
        let life = Lifetime::now(&*conn);
        conn.later(SOON, |c| c.read());
        conn.later(SOON * 3, |c| c.read());
        assert!(!life.went_away_within(&*conn, LONG).await);
        assert_eq!(conn.asked.load(Ordering::SeqCst), 2);

        // One read, and then herdd loses herdr: it went away.
        let conn = Conn::connected(5);
        let life = Lifetime::now(&*conn);
        conn.later(SOON, |c| c.read());
        conn.later(SOON * 3, |c| c.set(None));
        assert!(life.went_away_within(&*conn, LONG).await);
    }

    /// A lifetime that is over went away without a wait, and a herdd that neither loses
    /// herdr nor reads it again holds it for connected as before: after the wait, herdr
    /// counts as there.
    #[tokio::test]
    async fn the_wait_for_herdd_is_bounded() {
        let conn = Conn::connected(5);
        assert!(
            Lifetime(None)
                .went_away_within(&*conn, Duration::ZERO)
                .await
        );
        let life = Lifetime::now(&*conn);
        conn.set(Some(6));
        assert!(life.went_away_within(&*conn, Duration::ZERO).await);
        let life = Lifetime::now(&*conn);
        assert!(!life.went_away_within(&*conn, SOON).await);
    }

    #[test]
    fn a_held_first_prompt_is_named_by_what_held_it() {
        assert_eq!(held_reason("composer: Unsent"), "composer_not_empty");
        assert_eq!(held_reason(gate::NOT_CURRENT), "herdr_not_settled");
        assert_eq!(held_reason("herdr is not connected"), "herdr_not_settled");
        assert_eq!(held_reason("status is working, not resting"), "not_resting");
        assert_eq!(held_reason("the session is blocked"), "prompt_held");
    }
}

//! The typing gate (harness.md T1 to T9): [`precheck`] (read-only, may run
//! before intent), [`type_once`] (after intent: every check again on fresh reads, then one
//! `agent.prompt`, then the turn start) and [`type_exit`] (the same checks, one
//! `agent.prompt` with the manifest's exit line, then the agent leaving `agent.list`).
//!
//! Every typing step re-reads the session row (T1: live, bound, no open permission request
//! from herd's own hook, not `composer_dirty`), requires the row's binding to be current
//! ([`binding_current`]: herdr connected outside the reconnect grace, or the row bound in
//! the herdr lifetime that answers), requires the agent herdr resolves for the row to be
//! the one herd started ([`same_agent`]: in the row's pane, with the row's terminal, because
//! pane ids are reused after a herdr restart, and with the row's name and kind, because a
//! pane keeps its terminal when another agent starts in it), and checks status and composer
//! on fresh reads. When the binding is current and herdr names another agent, the row ends
//! `lost` with a notice before anything is read or typed (`disown`).
//!
//! The check and the keystrokes name the same target: the agent's name. herdr resolves an
//! agent target by name first and only then by pane or terminal id, so a check by pane id
//! followed by `agent.prompt` naming a terminal id could reach an agent of the owner's that
//! is named like that id. herdr refuses to start a second agent with a name it already has
//! (and answers `agent_target_ambiguous` if two ever share one), so while herd's agent runs
//! its name reaches only herd's agent. The last check before the keystrokes is asked right
//! before them and must be answered within [`FRESH`]: a slow answer may describe the pane as
//! it was before herd's agent exited and another agent started in its shell.

use std::time::{Duration, Instant};

use herd_composer::{Read, ReadKind};
use herd_protocol::{EventKind, IncidentKind, SessionState, SessionStatus};
use herd_store::model::{
    EventDraft, IncidentSource, Origin, Session, SessionEnd, SessionPatch, Subject,
};
use herdr_client::{
    AgentInfo, AgentPromptParams, AgentStatus, ErrorCode, PaneReadParams, ReadFormat, ReadSource,
};

use crate::{check, ExecDeps, ExecHandle};

/// What the precheck found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pre {
    /// Typing may go ahead.
    Ready {
        /// The fresh status.
        status: SessionStatus,
        /// The harness version.
        version: String,
        /// The version whose composer checks passed: `version` itself, or the tested
        /// version a later `version` runs on (`[probe].newer`).
        checks: String,
    },
    /// Not now; why.
    Held(String),
    /// Never: why (`no_composer`).
    Refused(String),
}

/// What typing did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Typed {
    /// Typed and a turn started.
    Typed,
    /// Nothing was typed; why.
    Held(String),
    /// Typed or maybe typed, and no turn was seen; why.
    Unknown(String),
}

/// What typing an exit line did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exit {
    /// Typed, and the agent left `agent.list` within `exit_timeout_ms`.
    Left,
    /// Typed, and the agent was still listed after `exit_timeout_ms`.
    StillListed,
    /// Nothing was typed; why.
    Held(String),
    /// Maybe typed (no answer from herdr); why. Never followed by another side effect.
    Unknown(String),
    /// Typed, and then another terminal answered in the pane: it is not this session's
    /// pane any more. Nothing more may be done to it.
    Replaced(String),
}

/// herdr's agent status as a session status: `idle` and `done` stay apart here and are one
/// resting state through [`SessionStatus::is_resting`].
pub fn session_status(s: &AgentStatus) -> SessionStatus {
    match s {
        AgentStatus::Idle => SessionStatus::Idle,
        AgentStatus::Working => SessionStatus::Working,
        AgentStatus::Blocked => SessionStatus::Blocked,
        AgentStatus::Done => SessionStatus::Done,
        _ => SessionStatus::Unknown,
    }
}

/// The harness version that matters for typing into a session: the one it was started
/// with (stored on the row), else the binary on disk now.
async fn version_of(h: &ExecHandle, session: &Session) -> Option<String> {
    if let Some(v) = &session.harness_version {
        return Some(v.clone());
    }
    probe_version(&h.inner.deps, &session.harness).await
}

/// The row was bound in the herdr lifetime that answers now: since herdd connected, or to a
/// terminal herdr has listed since (`HerdrAccess::terminals`). herdr never gives a terminal id
/// out again, so either way the row's terminal id (and pane id) came from this herdr and
/// cannot be ids of an earlier lifetime that herdr reused. A herdd restart or a reconnect to
/// the same herdr keeps the binding; a herdr restart gives every pane a new terminal.
pub fn bound_this_lifetime(deps: &ExecDeps, row: &Session) -> bool {
    let Some(since) = deps.herdr.connected_since() else {
        return false;
    };
    row.bound_at.is_some_and(|bound| bound >= since)
        || row
            .terminal_id
            .as_ref()
            .is_some_and(|t| deps.herdr.terminals().contains(t))
}

/// The row's stored binding belongs to the herdr that answers: herdr is
/// connected outside the reconnect grace, or the row was bound in this lifetime. Within
/// the grace a row bound before the connection may still hold ids of the earlier lifetime;
/// a row bound since cannot. This is what lets herd type the first prompt of a session it
/// started in the first seconds after herdd connects (live smoke, second run).
pub fn binding_current(deps: &ExecDeps, row: &Session) -> bool {
    deps.herdr.settled() || bound_this_lifetime(deps, row)
}

/// How the agent herdr names in the row's pane is herd's ([`same_agent`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// herdr reports the manifest's kind.
    Reported,
    /// herdr lists the agent with no kind (`agent: null`), as herdr 0.9.5 lists Codex
    /// 0.154.0 while it starts and again while it shuts down: herd's agent starting or
    /// leaving. Nothing is read from or typed into it.
    NotYet,
}

/// The agent herdr names in the row's pane is the one herd started for this row: the row's
/// terminal, and the name and kind herd started it with. herdr keeps a pane's terminal id
/// when the agent in it exits, so another agent started in herd's pane (by the owner, or by
/// anyone typing into the shell herd's agent left behind) holds the same terminal; only its
/// name and kind tell it apart. Every read, keystroke and close checks this first.
///
/// An agent with no kind is herd's ([`Kind::NotYet`]) only in the row's pane, with the row's
/// terminal and exact name; a kind that shows up must be the manifest's. Anything else is
/// another agent. herdr never gives a terminal id out again, so an answer that names the
/// row's terminal shows a binding of the herdr lifetime that answers: herd's agent that shuts
/// down after its exit line is still herd's after a herdd restart, and `session.close` closes
/// its pane instead of leaving it half closed.
pub fn same_agent(deps: &ExecDeps, row: &Session, agent: &AgentInfo) -> Result<Kind, String> {
    let pane = row.pane_id.as_deref().unwrap_or("?");
    let Some(terminal) = row.terminal_id.as_deref() else {
        return Err("the session has no terminal".into());
    };
    if agent.pane_id != pane {
        return Err(format!(
            "herdr answers with an agent in pane {}, not the session's pane {pane}",
            agent.pane_id
        ));
    }
    if agent.terminal_id != terminal {
        return Err(format!(
            "pane {pane} holds terminal {}, not the session's {terminal}",
            agent.terminal_id
        ));
    }
    if row.name.is_none() || agent.name != row.name {
        return Err(format!(
            "pane {pane} holds an agent named {:?}, not the session's {:?}: another agent \
             than the one herd started",
            agent.name, row.name
        ));
    }
    let kind = deps
        .profile
        .borrow()
        .manifests
        .get(&row.harness)
        .map(|m| m.herdr_kind.clone());
    if kind.is_none() {
        return Err(format!(
            "pane {pane} holds an agent of kind {:?}, and the session's harness {} has no \
             manifest",
            agent.agent, row.harness
        ));
    }
    if no_kind(agent) {
        return Ok(Kind::NotYet);
    }
    if agent.agent != kind {
        return Err(format!(
            "pane {pane} holds an agent of kind {:?}, not the session's {:?}",
            agent.agent, kind
        ));
    }
    Ok(Kind::Reported)
}

/// herdr lists the agent without a kind.
pub(crate) fn no_kind(agent: &AgentInfo) -> bool {
    agent.agent.as_deref().is_none_or(str::is_empty)
}

/// Why typing is held: the grace text, kept apart so a start that runs out of time can say
/// what held it instead of naming the composer.
pub(crate) const NOT_CURRENT: &str =
    "herdr is within its reconnect grace and the session was bound before this herdr lifetime";

/// The oldest an answer of herdr's may be when herd writes on the strength of it: the time
/// from sending the request to reading the answer. A slower answer may describe a pane as it
/// was before herd's agent exited and another agent started there, so it is asked again.
pub const FRESH: Duration = Duration::from_millis(400);

/// How many times a check is asked again for an answer within [`FRESH`].
pub(crate) const FRESH_TRIES: usize = 5;

/// `agent.get` of `target`, asked again while herdr answers more slowly than [`FRESH`]. An
/// error other than "not found" is returned at once: nothing is done on it. Err: herdr never
/// answered within [`FRESH`].
pub(crate) async fn agent_now(
    client: &herdr_client::Client,
    target: &str,
) -> Result<Result<AgentInfo, herdr_client::Error>, String> {
    for _ in 0..FRESH_TRIES {
        let t0 = Instant::now();
        let r = client.agent_get(target).await;
        let settled = matches!(&r, Err(e) if !e.is_not_found());
        if settled || t0.elapsed() <= FRESH {
            return Ok(r);
        }
    }
    Err(format!(
        "herdr answered agent.get {target} more slowly than {} ms {FRESH_TRIES} times",
        FRESH.as_millis()
    ))
}

/// What herdr says one pane holds ([`agent_in_pane`]).
pub(crate) enum InPane {
    /// No agent.
    Empty,
    /// This agent (herdr placed it in the pane asked about).
    Agent(Box<AgentInfo>),
}

/// The agent in `pane`, whose terminal is `terminal`, if any. herdr resolves an agent target
/// by name first, so `agent.get` of a pane id answers with an agent of the owner's named like
/// that id when there is one; such an answer says nothing about the pane, and the pane's
/// terminal id is asked next. "Not found" for either means the pane holds no agent: herdr
/// finds an agent by the id of its pane or terminal when no agent has that name. Err: herdr
/// did not answer, or both ids are names of agents elsewhere.
pub(crate) async fn agent_in_pane(
    client: &herdr_client::Client,
    pane: &str,
    terminal: &str,
) -> Result<InPane, String> {
    for target in [pane, terminal] {
        match client.agent_get(target).await {
            Err(e) if e.is_not_found() => return Ok(InPane::Empty),
            Ok(a) if a.pane_id == pane => return Ok(InPane::Agent(Box::new(a))),
            Ok(_) => {}
            Err(e) => return Err(format!("agent.get {target}: {e}")),
        }
    }
    Err(format!(
        "agents elsewhere are named like pane {pane} and its terminal {terminal}: herdr cannot \
         be asked what the pane holds"
    ))
}

/// The agent herdr resolves for the row's name, asked within [`FRESH`] and checked with
/// [`same_agent`]. When herdr names another agent while the binding is current, the row ends
/// `lost` first ([`disown`]).
async fn own_agent_now(
    deps: &ExecDeps,
    client: &herdr_client::Client,
    row: &Session,
) -> Result<AgentInfo, String> {
    let Some(name) = row.name.as_deref() else {
        return Err("the session has no agent name".into());
    };
    let agent = match agent_now(client, name).await? {
        Ok(a) => a,
        Err(e) if e.is_not_found() => {
            // herdr has no agent by that name: herd's agent is gone. When another agent runs
            // in the row's pane (started in the shell herd's agent left), the row ends now,
            // before anything else is read; an empty pane is left to observation.
            if let (Some(pane), Some(terminal)) = (&row.pane_id, &row.terminal_id) {
                if let Ok(InPane::Agent(a)) = agent_in_pane(client, pane, terminal).await {
                    let why = format!(
                        "pane {pane} holds another agent ({:?}, kind {:?}) than the one herd \
                         started",
                        a.name, a.agent
                    );
                    disown(deps, row, &why).await;
                    return Err(why);
                }
            }
            return Err(format!("agent.get {name}: {e}"));
        }
        Err(e) => return Err(format!("agent.get {name}: {e}")),
    };
    match same_agent(deps, row, &agent) {
        Ok(Kind::Reported) => Ok(agent),
        // herd's agent starting or leaving: nothing is read from or typed into it now.
        Ok(Kind::NotYet) => Err(format!(
            "herdr lists the session's agent {name} with no kind yet (starting or leaving)"
        )),
        Err(why) => {
            disown(deps, row, &why).await;
            Err(why)
        }
    }
}

/// The last `lines` lines of the row's pane as plain text, for the judge (`judge.rs`). Read
/// after the checks of every read: the binding is current and herdr names herd's own agent
/// in the pane ([`same_agent`]). The caller has checked that the row is live and herd's.
pub(crate) async fn read_own_pane(
    deps: &ExecDeps,
    row: &Session,
    lines: u32,
) -> Result<String, String> {
    let Some(client) = deps.herdr.client() else {
        return Err("herdr is not connected".into());
    };
    if !binding_current(deps, row) {
        return Err(NOT_CURRENT.into());
    }
    let (Some(pane), Some(_)) = (row.pane_id.clone(), row.terminal_id.as_deref()) else {
        return Err("the session has no pane".into());
    };
    own_agent_now(deps, &client, row).await?;
    client
        .pane_read(&PaneReadParams::new(pane, ReadSource::RecentUnwrapped).lines(lines))
        .await
        .map(|r| r.text)
        .map_err(|e| format!("pane.read: {e}"))
}

/// The version of the harness binary on disk now.
pub(crate) async fn probe_version(deps: &ExecDeps, harness: &str) -> Option<String> {
    let m = deps.profile.borrow().manifests.get(harness).cloned()?;
    let probe = deps.versions.clone();
    tokio::task::spawn_blocking(move || probe.version(&m))
        .await
        .ok()
        .flatten()
}

/// Which open `blocked` incidents a typing step may pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    /// None: every open `blocked` from a report, a question or herdr refuses (first prompts,
    /// exit lines, nudges).
    Strict,
    /// An open `blocked` passes only when every open one is a `herd ask` question: the
    /// agent waits for an answer in its composer. herdr's fresh status must still be resting
    /// and the composer must still read empty, so a permission prompt, Claude's own question
    /// tool and the plan dialog (herdr shows it `done`; typing approves the plan) keep
    /// refusing. `pane.reply` and `session.wake` type this way.
    PastAsk,
}

/// T1 on a fresh read of the row: live and bound to an agent herd started (not restored:
/// every read and every key of the gate goes to herd's own agent only), no open blocked
/// incident from a report (herd's own hook or extension) or a blocked status, the composer
/// not dirty. With [`Pass::PastAsk`], open blocked incidents that are all `herd ask`
/// questions do not refuse (the stored status is then `blocked` by the question).
pub(crate) async fn t1(deps: &ExecDeps, session_id: &str, pass: Pass) -> Result<Session, String> {
    let sid = session_id.to_string();
    let row = deps.store.read(move |v| {
        let s = v.session(&sid)?;
        let b = v.open_blocked_all(&sid)?;
        let own = v.bound_by_herd(&sid)?;
        Ok::<_, herd_store::Error>((s, b, own))
    });
    let (fresh, blocked, own) = match row.await {
        Ok((Some(s), b, own)) => (s, b, own),
        _ => return Err("the session row cannot be read".into()),
    };
    if fresh.state != SessionState::Live || fresh.terminal_id.is_none() || fresh.pane_id.is_none() {
        return Err(format!("session is {} and not bound", fresh.state));
    }
    if !own {
        return Err(
            "the session is bound to an agent herd did not start (restored or unmanaged)".into(),
        );
    }
    if !blocked.is_empty() {
        let all_ask = blocked.iter().all(|b| b.source_is(IncidentSource::Ask));
        let reported = blocked
            .iter()
            .any(|b| b.source_is(IncidentSource::Report) || b.source_is(IncidentSource::Ask));
        let passes = pass == Pass::PastAsk && all_ask;
        if !passes && (reported || fresh.status == SessionStatus::Blocked) {
            return Err("the session is blocked".into());
        }
    }
    if fresh.composer_dirty {
        return Err("the composer may hold text herd typed".into());
    }
    Ok(fresh)
}

/// T3's version rule: the running version and the tested version whose composer set checks
/// it ([`check::checks_version`]), else `no_composer`. When a later version runs on a tested
/// version's checks (`[probe].newer`), one notice says so.
async fn tested_version(h: &ExecHandle, row: &Session) -> Result<(String, String), String> {
    let deps = &h.inner.deps;
    let Some(version) = version_of(h, row).await else {
        return Err("no_composer".into());
    };
    let found = {
        let profile = deps.profile.borrow();
        profile.manifests.get(&row.harness).and_then(|m| {
            let checks = check::checks_version(m, &*deps.composer, &row.harness, &version)?;
            let name = if m.display.is_empty() {
                m.id.clone()
            } else {
                m.display.clone()
            };
            Some((checks, name, m.probe.newer))
        })
    };
    let Some((checks, name, newer)) = found else {
        return Err("no_composer".into());
    };
    if let Some(limit) = newer.filter(|_| checks != version) {
        let text = format!(
            "{name} {version} runs on the screen checks of {checks}, as `newer = \"{}\"` \
             under [probe] allows. herd types into it only on screens those checks recognise.",
            limit.as_str()
        );
        notice_newer(deps, &row.harness, &version, &checks, text).await;
    }
    Ok((version, checks))
}

/// One notice per harness, running version and checks version: the counter
/// `newer:<harness>:<version>:<checks>` records that it was raised, in the same transaction.
async fn notice_newer(deps: &ExecDeps, harness: &str, version: &str, checks: &str, text: String) {
    let key = format!("newer:{harness}:{version}:{checks}");
    let _ = deps
        .store
        .write(Origin::herdd(), move |tx| {
            if tx.counter(&key, 0)? > 0 {
                return Ok(());
            }
            tx.count(&key, 0)?;
            tx.append_event(
                EventDraft::new(EventKind::NoticeRaised)
                    .field("kind", "harness_version")
                    .field("text", text),
            )?;
            Ok::<_, herd_store::Error>(())
        })
        .await;
}

/// T2 and T4 on fresh reads, for the agent bound to `row`, with the composer checks of
/// `version`.
async fn fresh_checks(
    deps: &ExecDeps,
    row: &Session,
    version: &str,
) -> Result<SessionStatus, String> {
    let Some(client) = deps.herdr.client() else {
        return Err("herdr is not connected".into());
    };
    if !binding_current(deps, row) {
        return Err(NOT_CURRENT.into());
    }
    let (Some(pane), Some(_)) = (row.pane_id.clone(), row.terminal_id.as_deref()) else {
        return Err("the session has no pane".into());
    };
    let agent = own_agent_now(deps, &client, row).await?;
    let status = session_status(&agent.agent_status);
    if !status.is_resting() {
        return Err(format!("status is {status}, not resting"));
    }
    let read = client
        .pane_read(&PaneReadParams {
            pane_id: pane,
            source: ReadSource::Visible,
            lines: None,
            format: ReadFormat::Ansi,
            strip_ansi: false,
        })
        .await
        .map_err(|e| format!("pane.read: {e}"))?;
    let verdict = deps.composer.check(
        &row.harness,
        version,
        &Read::new(ReadKind::VisibleAnsi, &read.text).with_status(status.as_str()),
    );
    if !verdict.is_empty() {
        return Err(format!("composer: {verdict:?}"));
    }
    // The read and the composer check take time, and herd's agent may exit and another agent
    // start in its shell meanwhile (the same pane and terminal): the agent once more, by the
    // name the keystrokes will name, answered within FRESH.
    let agent = own_agent_now(deps, &client, row).await?;
    let status = session_status(&agent.agent_status);
    if !status.is_resting() {
        return Err(format!("status is {status}, not resting"));
    }
    Ok(status)
}

/// T1 to T4, read-only.
pub async fn precheck(h: &ExecHandle, session: &Session) -> Pre {
    precheck_for(h, session, Pass::Strict).await
}

/// [`precheck`] with the given [`Pass`].
pub async fn precheck_for(h: &ExecHandle, session: &Session, pass: Pass) -> Pre {
    let deps = &h.inner.deps;
    let fresh = match t1(deps, &session.id, pass).await {
        Ok(s) => s,
        Err(why) => return Pre::Held(why),
    };
    let (version, checks) = match tested_version(h, &fresh).await {
        Ok(v) => v,
        Err(why) => return Pre::Refused(why),
    };
    match fresh_checks(deps, &fresh, &checks).await {
        Ok(status) => Pre::Ready {
            status,
            version,
            checks,
        },
        Err(why) => Pre::Held(why),
    }
}

/// Everything again right before typing: T1 on a fresh row, T3's version, T2 and T4 on
/// fresh reads. Returns the fresh row and the client.
async fn ready_to_type(
    h: &ExecHandle,
    session: &Session,
    pass: Pass,
) -> Result<(Session, herdr_client::Client, String), String> {
    let deps = &h.inner.deps;
    let fresh = t1(deps, &session.id, pass).await?;
    let (_, checks) = tested_version(h, &fresh).await?;
    fresh_checks(deps, &fresh, &checks).await?;
    let client = deps
        .herdr
        .client()
        .ok_or_else(|| "herdr is not connected".to_string())?;
    let name = fresh
        .name
        .clone()
        .ok_or_else(|| "the session has no agent name".to_string())?;
    Ok((fresh, client, name))
}

/// T5: `agent.prompt` once, aimed at the agent's name: the target the last check resolved
/// ([`own_agent_now`]). herdr resolves a target by name first, so a pane or terminal id could
/// reach an agent of the owner's named like that id, and a pane id is reused for the next
/// pane herdr opens; the name of a running agent is held by that agent alone, and another
/// agent started in herd's shell after the check has another name and gets nothing. herdr
/// answers with the agent it typed into: anything but herd's agent there ends the row and
/// stops the step. Ok: herdr took it. Err(Ok(why)): refused, nothing typed. Err(Err(why)):
/// no answer (maybe typed), or typed into another agent; the composer is marked dirty.
async fn prompt_once(
    deps: &ExecDeps,
    client: &herdr_client::Client,
    row: &Session,
    text: &str,
) -> Result<(), Result<String, String>> {
    let session = row.id.as_str();
    let Some(name) = row.name.clone() else {
        return Err(Ok("the session has no agent name".into()));
    };
    let sent = client
        .agent_prompt(&AgentPromptParams {
            target: name,
            text: text.to_string(),
            wait: None,
        })
        .await;
    match sent {
        Ok(a) => match same_agent(deps, row, &a) {
            Ok(_) => Ok(()),
            Err(why) => {
                mark_dirty(deps, session).await;
                disown(deps, row, &why).await;
                Err(Err(format!("agent.prompt reached another agent: {why}")))
            }
        },
        Err(e) if e.is_outcome_unknown() => {
            mark_dirty(deps, session).await;
            Err(Err(format!("agent.prompt: {e}")))
        }
        Err(e) => {
            let held = matches!(
                e.code(),
                Some(ErrorCode::AgentBlocked) | Some(ErrorCode::AgentNotReady)
            );
            Err(Ok(if held {
                format!("agent.prompt: {e}")
            } else {
                format!("agent.prompt refused: {e}")
            }))
        }
    }
}

/// After intent: every check again (T1 to T4), then T5 (`agent.prompt` once) and T6 (the
/// turn start within `start_timeout_ms`).
pub async fn type_once(h: &ExecHandle, session: &Session, text: &str) -> Typed {
    type_once_for(h, session, text, Pass::Strict).await
}

/// [`type_once`] with the given [`Pass`].
pub async fn type_once_for(h: &ExecHandle, session: &Session, text: &str, pass: Pass) -> Typed {
    let deps = &h.inner.deps;
    let (fresh, client, name) = match ready_to_type(h, session, pass).await {
        Ok(x) => x,
        Err(why) => return Typed::Held(why),
    };
    let pane = fresh.pane_id.clone().unwrap_or_default();
    let start_timeout = deps
        .profile
        .borrow()
        .manifests
        .get(&fresh.harness)
        .map(|m| m.wake.start_timeout_ms)
        .unwrap_or(5000);
    match prompt_once(deps, &client, &fresh, text).await {
        Ok(()) => {}
        Err(Ok(why)) => return Typed::Held(why),
        Err(Err(why)) => return Typed::Unknown(why),
    }
    // T6: the turn start.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(start_timeout);
    loop {
        if let Ok(a) = client.agent_get(&name).await {
            if let Err(why) = same_agent(deps, &fresh, &a) {
                // Another agent took the pane after the prompt: nothing more is done to it.
                mark_dirty(deps, &fresh.id).await;
                disown(deps, &fresh, &why).await;
                return Typed::Unknown(format!("pane {pane} holds another agent after the prompt"));
            }
            if a.agent_status == AgentStatus::Working {
                let sid = fresh.id.clone();
                let _ = deps
                    .store
                    .write(Origin::herdd(), move |tx| {
                        tx.set_session_status(&sid, SessionStatus::Working, None, None)?;
                        // herdr says `working`, so an open `blocked` ends here, as the
                        // observer ends it on a change to `working`: the observer
                        // sees no change once this row already reads `working`, and a
                        // `herd ask` answered by a reply would otherwise stay open.
                        for i in tx.incidents_of(None, Some(&sid))? {
                            if i.closed_at.is_none()
                                && i.kind == IncidentKind::SessionBlocked.as_str()
                            {
                                tx.close_incident(i.id)?;
                            }
                        }
                        Ok::<_, herd_store::Error>(())
                    })
                    .await;
                return Typed::Typed;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            mark_dirty(deps, &fresh.id).await;
            return Typed::Unknown("no turn started".into());
        }
        tokio::time::sleep(deps.timings.turn_poll).await;
    }
}

/// `session.close`'s clean path (harness.md section 3 "Closing"): every check again (T1 to
/// T4), the exit line with `agent.prompt` once, then wait up to `exit_timeout` for the
/// agent to leave `agent.list`. An exit line never starts a turn, so success is the agent
/// leaving, not `working`.
pub async fn type_exit(
    h: &ExecHandle,
    session: &Session,
    text: &str,
    exit_timeout: Duration,
) -> Exit {
    let deps = &h.inner.deps;
    let (fresh, client, name) = match ready_to_type(h, session, Pass::Strict).await {
        Ok(x) => x,
        Err(why) => return Exit::Held(why),
    };
    match prompt_once(deps, &client, &fresh, text).await {
        Ok(()) => {}
        Err(Ok(why)) => return Exit::Held(why),
        Err(Err(why)) => return Exit::Unknown(why),
    }
    let deadline = tokio::time::Instant::now() + exit_timeout;
    loop {
        // Left only when herdr has no agent by that name any more. An agent by that name in
        // another pane, with another terminal or of another kind is not this session's agent;
        // herd's agent listed with no kind is leaving ([`Kind::NotYet`]): keep waiting.
        // Any other error (herdr shutting down, busy, a timeout) says nothing: keep asking
        // until the deadline. Whatever the pane holds after the agent left is checked again
        // before it is closed.
        match client.agent_get(&name).await {
            Ok(a) => {
                if let Err(why) = same_agent(deps, &fresh, &a) {
                    disown(deps, &fresh, &why).await;
                    return Exit::Replaced(why);
                }
            }
            Err(e) if e.is_not_found() => return Exit::Left,
            Err(_) => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return Exit::StillListed;
        }
        tokio::time::sleep(deps.timings.turn_poll).await;
    }
}

/// The row's binding is current and herdr says its pane holds another agent than the one
/// herd started (another terminal, or another name or kind in the same terminal): herd's
/// agent is not there any more. The row ends `lost`, with a notice and, for a row herd
/// started, `session.gone`, so nothing reads, types into or closes that pane on its behalf
/// again. Observation then sees the agent in the pane as one of its own rows (unmanaged), or
/// binds the lost row to it as a restore (`restored`), never as herd's. Only the binding the
/// check was made on is ended: a row bound again since is left as it is.
pub(crate) async fn disown(deps: &ExecDeps, row: &Session, why: &str) {
    let (sid, terminal, pane, why) = (
        row.id.clone(),
        row.terminal_id.clone(),
        row.pane_id.clone(),
        why.to_string(),
    );
    let _ = deps
        .store
        .write(Origin::herdd(), move |tx| {
            let Some(s) = tx.session(&sid)? else {
                return Ok(());
            };
            if s.state != SessionState::Live
                || terminal.is_none()
                || s.terminal_id != terminal
                || s.pane_id != pane
            {
                return Ok(());
            }
            tx.end_session(
                &sid,
                SessionEnd::Lost,
                "another agent holds the session's pane",
            )?;
            tx.append_event(
                EventDraft::new(EventKind::NoticeRaised)
                    .subject(Subject::session(&sid))
                    .field("kind", "replaced")
                    .field(
                        "text",
                        format!(
                            "session {sid}: {why}; herd no longer reads, types into or closes \
                             that pane"
                        ),
                    ),
            )?;
            if s.role.is_some() {
                let head = s.bound_at.unwrap_or(s.created_at).to_string();
                tx.open_incident(
                    IncidentKind::SessionGone,
                    &format!("session:{sid}"),
                    &head,
                    Subject::session(&sid),
                    IncidentSource::Herd,
                )?;
            }
            Ok::<_, herd_store::Error>(())
        })
        .await;
}

async fn mark_dirty(deps: &ExecDeps, session: &str) {
    let sid = session.to_string();
    let _ = deps
        .store
        .write(Origin::herdd(), move |tx| {
            tx.update_session(
                &sid,
                SessionPatch {
                    composer_dirty: Some(true),
                    ..SessionPatch::default()
                },
                "typed text without a turn start",
            )
        })
        .await;
}

// ------------------------------------------------------------------ hooks (X6)

/// What handing a message to herd's waiter did ([`hook_once`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hooked {
    /// The hook took it and a turn started.
    Woke,
    /// Nothing was handed over; why. The checks before the hand-over failed.
    Held(String),
    /// No waiter took it: none was connected, or herdd could not write to it. Nothing
    /// reached the agent, so the message may still be typed.
    Gone,
    /// The hook took it, or may have, and no turn was seen; why. Never followed by typing.
    NoTurn(String),
}

/// How long herdd may take to say whether it wrote a message to the hook.
const HOOK_ACK: Duration = Duration::from_secs(10);

/// herd's own agent, on fresh reads, rests: the binding is current, herdr names the agent
/// herd started ([`same_agent`]), and its status is `idle` or `done`.
async fn resting_now(
    deps: &ExecDeps,
    client: &herdr_client::Client,
    row: &Session,
) -> Result<SessionStatus, String> {
    if !binding_current(deps, row) {
        return Err(NOT_CURRENT.into());
    }
    let agent = own_agent_now(deps, client, row).await?;
    let status = session_status(&agent.agent_status);
    if !status.is_resting() {
        return Err(format!("status is {status}, not resting"));
    }
    Ok(status)
}

/// The precheck of a message a hook carries, read-only: T1, and herd's agent resting on
/// fresh reads. Nothing is typed, so there is no screen check: the composer may hold the
/// owner's draft.
pub async fn hook_precheck(h: &ExecHandle, session: &Session, pass: Pass) -> Pre {
    let deps = &h.inner.deps;
    let fresh = match t1(deps, &session.id, pass).await {
        Ok(s) => s,
        Err(why) => return Pre::Held(why),
    };
    let Some(client) = deps.herdr.client() else {
        return Pre::Held("herdr is not connected".into());
    };
    match resting_now(deps, &client, &fresh).await {
        Ok(status) => Pre::Ready {
            status,
            version: fresh.harness_version.clone().unwrap_or_default(),
            checks: String::new(),
        },
        Err(why) => Pre::Held(why),
    }
}

/// After intent: a message through herd's waiter instead of keystrokes. T1 and a resting
/// agent again on fresh reads, then the waiter gets the text, herdd writes it to the hook,
/// and the hook's exit wakes the session with it (Claude Code), or herd's extension gives it
/// to the session (Pi). Then T6: a turn must start within
/// `start_timeout_ms`. Nothing is typed, so the composer is never marked dirty.
pub async fn hook_once(h: &ExecHandle, session: &Session, text: &str, pass: Pass) -> Hooked {
    let deps = &h.inner.deps;
    let fresh = match t1(deps, &session.id, pass).await {
        Ok(s) => s,
        Err(why) => return Hooked::Held(why),
    };
    let Some(client) = deps.herdr.client() else {
        return Hooked::Held("herdr is not connected".into());
    };
    if let Err(why) = resting_now(deps, &client, &fresh).await {
        return Hooked::Held(why);
    }
    let Some(waiter) = h.take_waiter(&fresh.id) else {
        return Hooked::Gone;
    };
    let (ack, acked) = tokio::sync::oneshot::channel();
    if waiter.send((text.to_string(), ack)).is_err() {
        return Hooked::Gone;
    }
    match tokio::time::timeout(HOOK_ACK, acked).await {
        Ok(Ok(true)) => {}
        // herdd could not write it, or dropped it unwritten: the hook never had it.
        Ok(Ok(false)) | Ok(Err(_)) => return Hooked::Gone,
        Err(_) => return Hooked::NoTurn("herdd did not say whether the hook got it".into()),
    }
    let name = fresh.name.clone().unwrap_or_default();
    let start_timeout = deps
        .profile
        .borrow()
        .manifests
        .get(&fresh.harness)
        .map(|m| m.wake.start_timeout_ms)
        .unwrap_or(5000);
    // T6: the turn start.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(start_timeout);
    loop {
        if let Ok(a) = client.agent_get(&name).await {
            if let Err(why) = same_agent(deps, &fresh, &a) {
                disown(deps, &fresh, &why).await;
                return Hooked::NoTurn(format!(
                    "another agent holds the pane after the hook: {why}"
                ));
            }
            if a.agent_status == AgentStatus::Working {
                turn_started(deps, &fresh.id).await;
                return Hooked::Woke;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Hooked::NoTurn("no turn started after the hook".into());
        }
        tokio::time::sleep(deps.timings.turn_poll).await;
    }
}

/// A message reached the agent and it works on it: the row says `working`, and an open
/// `blocked` ends, as [`type_once_for`] ends it once its turn starts.
pub(crate) async fn turn_started(deps: &ExecDeps, session: &str) {
    let sid = session.to_string();
    let _ = deps
        .store
        .write(Origin::herdd(), move |tx| {
            tx.set_session_status(&sid, SessionStatus::Working, None, None)?;
            for i in tx.incidents_of(None, Some(&sid))? {
                if i.closed_at.is_none() && i.kind == IncidentKind::SessionBlocked.as_str() {
                    tx.close_incident(i.id)?;
                }
            }
            Ok::<_, herd_store::Error>(())
        })
        .await;
}

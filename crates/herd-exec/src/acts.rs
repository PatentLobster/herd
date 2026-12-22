//! The board's acts on a session herd started: `pane.focus`,
//! the typing acts `pane.reply`, `session.wake`, `nudge.continue` and `nudge.report`, and
//! `session.restart`. `pane.focus` also reaches a pane herd did not start, for the owner only,
//! and does nothing to it but bring it forward. `pane.move`, `pane.swap` and
//! `pane.resize` arrange any herdr pane, herd's own or not, for the owner on the web only,
//! and do nothing to a pane but change where it sits and how big it is.
//!
//! Each runs the intent's checks read-only first (pause, level, the act check), so an
//! approved command found again by a rescan reads nothing from herdr when its intent would
//! not go ahead. A typing act is held before intent while the pane is in use (T3): it stays
//! `approved` and is retried on the next poll until it expires. Every keystroke goes through
//! the gate ([`gate::type_once_for`]); `pane.reply` and `session.wake` may pass an open
//! `herd ask` question, the nudges never pass any open `blocked`.

use std::time::Duration;

use herd_profile::ActiveProfile;
use herd_protocol::kinds::{PaneMove, PaneResize, PaneSwap};
use herd_protocol::{CommandKind, CommandStatus, EventKind, PermMode, Role};
use herd_store::model::{
    Command, CommandFilter, EventDraft, Origin, Outcome, Restart, Session, SessionEnd,
    SessionPatch, SessionState, Subject,
};
use herd_store::{Intent, IntentCheck, Running as Run, View};
use herdr_client::{
    Client, PaneDirection, PaneInfo, PaneMoveDestination, PaneMoveParams, PaneResizeParams,
    PaneSwapParams, SplitDirection,
};
use serde_json::{json, Map, Value};

use crate::check::{intent_check, Prepared};
use crate::close::{self, Done};
use crate::gate::{self, Hooked, InPane, Pass, Pre, Typed};
use crate::start::{self, Row};
use crate::{End, ExecHandle, Ran};

fn params_of(cmd: &Command) -> Map<String, Value> {
    match cmd.params.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn session_param(params: &Map<String, Value>) -> Option<String> {
    params
        .get("session")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The intent's checks, read-only, before anything is read from herdr.
async fn would_go(
    h: &ExecHandle,
    kind: CommandKind,
    id: &str,
    params: &Map<String, Value>,
    prepared: &Prepared,
) -> bool {
    let deps = &h.inner.deps;
    let (cid, p2, prof, comp, prep) = (
        id.to_string(),
        params.clone(),
        deps.profile.borrow().clone(),
        deps.composer.clone(),
        prepared.clone(),
    );
    deps.store
        .read(move |v| {
            // The store's own intent refuses any act while paused.
            if v.paused()? {
                return Ok(false);
            }
            Ok::<_, herd_store::Error>(match v.command(&cid)? {
                Some(c) => matches!(
                    intent_check(kind, v, &c, &p2, &prof, &*comp, &prep),
                    IntentCheck::Go
                ),
                None => false,
            })
        })
        .await
        .unwrap_or(false)
}

/// Records intent; None when the command does not go ahead (refused, back to suggested,
/// expired, paused).
pub(crate) async fn intent(
    h: &ExecHandle,
    kind: CommandKind,
    id: &str,
    params: Map<String, Value>,
    prepared: Prepared,
) -> Option<Run> {
    let deps = &h.inner.deps;
    let profile = deps.profile.borrow().clone();
    let composer = deps.composer.clone();
    match deps
        .store
        .record_intent(id.to_string(), move |tx, cmd| {
            Ok(intent_check(
                kind, tx, cmd, &params, &profile, &*composer, &prepared,
            ))
        })
        .await
    {
        Ok(Intent::Started(run)) => Some(run),
        _ => None,
    }
}

/// Ends a run with `end`, and a notice for an `unknown` end (never retried).
/// The notice's subject is the session, when the command names one.
pub(crate) async fn finish(
    h: &ExecHandle,
    run: Run,
    kind: CommandKind,
    sid: Option<&str>,
    end: End,
) {
    let deps = &h.inner.deps;
    let cid = run.command().id.clone();
    let (oc, notice) = match end {
        End::Done(v) => (Outcome::Done { result: Some(v) }, None),
        End::Failed(reason, v) => (
            Outcome::Failed {
                reason,
                result: Some(v),
            },
            None,
        ),
        End::Unknown(r) => {
            let notice = (r != "shutdown").then(|| {
                format!("{kind} {cid} ended unknown ({r}); it is never retried: look at the pane")
            });
            (Outcome::Unknown { reason: r }, notice)
        }
    };
    let subject = sid.map(Subject::session).unwrap_or_default();
    let _ = deps
        .store
        .finish_with(run, oc, move |tx, _| {
            if let Some(text) = notice {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .subject(subject)
                        .field("kind", "unknown")
                        .field("text", text),
                )?;
            }
            Ok(())
        })
        .await;
}

// ------------------------------------------------------------------- pane.focus

/// What a `pane.focus` brings forward.
enum FocusTarget {
    /// The pane of a row herd started and bound.
    Own(String),
    /// The pane of a row herd did not start or bind (unmanaged or restored).
    ForeignRow(String),
    /// A herdr pane id.
    Pane(String),
}

/// `pane.focus`. The intent's act check decides who may focus what (only the owner may focus
/// a pane herd did not start); which path runs is read before intent, and a row that
/// changed between the two fails closed on its own path.
///
/// - herd's own row: after intent, the row read again must be live, bound by herd, with a
///   binding that is current ([`gate::binding_current`]: herdr settled, or the row bound in
///   the herdr lifetime that answers, so a row bound before a herdd restart is focusable
///   as soon as herdr lists its terminal again), and herdr must say, within [`gate::FRESH`],
///   that its pane holds the agent herd started ([`gate::same_agent`]). Only then
///   `pane.focus` of that pane.
/// - A pane herd did not start ([`foreign_focus_work`]): herdr must say, within
///   [`gate::FRESH`], that the pane is there now (`pane.get`, a listing call), and for a row
///   that it still holds the row's terminal. Only then `pane.focus` of that pane: nothing is
///   read from it, typed into it, or changed on it.
pub(crate) async fn focus(h: &ExecHandle, cmd: Command) -> Ran {
    let kind = CommandKind::PaneFocus;
    let params = params_of(&cmd);
    let target = match (
        session_param(&params),
        params.get("pane").and_then(Value::as_str),
    ) {
        (Some(sid), _) => {
            let s = sid.clone();
            let own = h
                .inner
                .deps
                .store
                .read(move |v| v.bound_by_herd(&s))
                .await
                // Unreadable: herd's own path, which reads the row again and fails closed.
                .unwrap_or(true);
            if own {
                FocusTarget::Own(sid)
            } else {
                FocusTarget::ForeignRow(sid)
            }
        }
        (None, Some(pane)) => FocusTarget::Pane(pane.to_string()),
        (None, None) => return Ran::Ended,
    };
    let prepared = h.prepare(kind, &params, None).await;
    let Some(run) = intent(h, kind, &cmd.id, params, prepared).await else {
        return Ran::Ended;
    };
    let sid = match &target {
        FocusTarget::Own(s) | FocusTarget::ForeignRow(s) => Some(s.clone()),
        FocusTarget::Pane(_) => None,
    };
    let work = async {
        match &target {
            FocusTarget::Own(s) => focus_work(h, s).await,
            FocusTarget::ForeignRow(s) => foreign_focus_work(h, Some(s), None).await,
            FocusTarget::Pane(p) => foreign_focus_work(h, None, Some(p)).await,
        }
    };
    let end = tokio::select! {
        r = work => r,
        _ = h.cancelled() => { h.note_cancelled(&cmd.id); End::Unknown("shutdown".into()) }
    };
    finish(h, run, kind, sid.as_deref(), end).await;
    Ran::Ended
}

/// The owner's focus of a pane herd did not start: a row's pane (`sid`) or a pane id
/// (`pane`). Before each try the row is read again: `live`, with a pane, a terminal and a
/// current binding. Then herdr is asked with `pane.get` (a listing call), within
/// [`gate::FRESH`], that the pane is there now and, for a row, holds the row's terminal: a
/// pane id herdr does not have ends `failed` (`no_pane`), another terminal in the row's pane
/// ends `failed` (`stale_binding`), and nothing is guessed. Only then `pane.focus`. This path
/// never reads the pane's screen or processes, types, resizes, renames, moves or closes it,
/// and never changes the row (observation keeps it).
async fn foreign_focus_work(h: &ExecHandle, sid: Option<&str>, pane: Option<&str>) -> End {
    let deps = &h.inner.deps;
    let failed = |reason: &str, why: String| {
        let mut v = json!({ "why": why });
        if let Some(s) = sid {
            v["session"] = json!(s);
        }
        if let Some(p) = pane {
            v["pane"] = json!(p);
        }
        End::Failed(reason.to_string(), v)
    };
    let Some(client) = deps.herdr.client() else {
        return failed("herdr_unavailable", "herdr is not connected".into());
    };
    if deps.herdr.readonly() {
        return failed(
            "herdr_readonly",
            "another herd instance acts on this herdr".into(),
        );
    }
    for _ in 0..gate::FRESH_TRIES {
        let (pane, terminal) = match sid {
            Some(sid) => {
                let s = sid.to_string();
                let row = match deps.store.read(move |v| v.session(&s)).await {
                    Ok(Some(r)) => r,
                    _ => return failed("session_row", "the session row cannot be read".into()),
                };
                let (Some(p), Some(t)) = (row.pane_id.clone(), row.terminal_id.clone()) else {
                    return failed("state", format!("session is {} and not bound", row.state));
                };
                if row.state != SessionState::Live {
                    return failed("state", format!("session is {}, not live", row.state));
                }
                if !gate::binding_current(deps, &row) {
                    return failed("lifetime", gate::NOT_CURRENT.into());
                }
                (p, Some(t))
            }
            None => match pane {
                Some(p) => (p.to_string(), None),
                None => return failed("invalid", "no session and no pane".into()),
            },
        };
        let t0 = std::time::Instant::now();
        let got = client.pane_get(&pane).await;
        if t0.elapsed() > gate::FRESH {
            continue;
        }
        match got {
            Ok(info) if info.pane_id != pane => {
                return failed(
                    "herdr_error",
                    format!("herdr answered pane.get {pane} with pane {}", info.pane_id),
                );
            }
            Ok(info) => {
                if let Some(t) = &terminal {
                    if &info.terminal_id != t {
                        return failed(
                            "stale_binding",
                            format!(
                                "pane {pane} holds terminal {}, not the session's {t}",
                                info.terminal_id
                            ),
                        );
                    }
                }
            }
            Err(e) if e.is_not_found() => {
                return failed("no_pane", format!("herdr has no pane {pane} now"));
            }
            Err(e) => return failed("herdr_error", format!("pane.get {pane}: {e}")),
        }
        let mut done = json!({ "pane": pane, "focused": true });
        if let Some(s) = sid {
            done["session"] = json!(s);
        }
        return match client.pane_focus(&pane).await {
            Ok(_) => End::Done(done),
            Err(e) if e.is_outcome_unknown() => End::Unknown(format!("pane.focus: {e}")),
            Err(e) => failed("herdr_error", format!("pane.focus: {e}")),
        };
    }
    failed(
        "herdr_slow",
        format!(
            "herdr answered the check before pane.focus more slowly than {} ms {} times",
            gate::FRESH.as_millis(),
            gate::FRESH_TRIES
        ),
    )
}

async fn focus_work(h: &ExecHandle, sid: &str) -> End {
    let deps = &h.inner.deps;
    let failed = |reason: &str, why: String| {
        End::Failed(reason.to_string(), json!({ "session": sid, "why": why }))
    };
    let Some(client) = deps.herdr.client() else {
        return failed("herdr_unavailable", "herdr is not connected".into());
    };
    if deps.herdr.readonly() {
        return failed(
            "herdr_readonly",
            "another herd instance acts on this herdr".into(),
        );
    }
    for _ in 0..gate::FRESH_TRIES {
        let s = sid.to_string();
        let read = deps
            .store
            .read(move |v| Ok::<_, herd_store::Error>((v.session(&s)?, v.bound_by_herd(&s)?)))
            .await;
        let (row, own) = match read {
            Ok((Some(r), own)) => (r, own),
            _ => return failed("session_row", "the session row cannot be read".into()),
        };
        let (Some(pane), Some(terminal)) = (row.pane_id.clone(), row.terminal_id.clone()) else {
            return failed("state", format!("session is {} and not bound", row.state));
        };
        if row.state != SessionState::Live || !own {
            return failed(
                "not_allowed",
                "herd did not start and bind the agent this session is bound to".into(),
            );
        }
        if !gate::binding_current(deps, &row) {
            return failed("lifetime", gate::NOT_CURRENT.into());
        }
        let t0 = std::time::Instant::now();
        let held = gate::agent_in_pane(&client, &pane, &terminal).await;
        if t0.elapsed() > gate::FRESH {
            continue;
        }
        match held {
            Ok(InPane::Agent(a)) => {
                if let Err(why) = gate::same_agent(deps, &row, &a) {
                    gate::disown(deps, &row, &why).await;
                    return failed("stale_binding", why);
                }
            }
            Ok(InPane::Empty) => {
                return failed("no_agent", format!("pane {pane} holds no agent"));
            }
            Err(why) => return failed("herdr_error", why),
        }
        return match client.pane_focus(&pane).await {
            Ok(_) => End::Done(json!({ "session": sid, "pane": pane, "focused": true })),
            Err(e) if e.is_outcome_unknown() => End::Unknown(format!("pane.focus: {e}")),
            Err(e) => failed("herdr_error", format!("pane.focus: {e}")),
        };
    }
    failed(
        "herdr_slow",
        format!(
            "herdr answered the check before pane.focus more slowly than {} ms {} times",
            gate::FRESH.as_millis(),
            gate::FRESH_TRIES
        ),
    )
}

// ------------------------------------------------- pane.move, pane.swap, pane.resize

/// What the owner asked herdr to do with the panes.
enum Arrange {
    Move(PaneMove),
    Swap(PaneSwap),
    Resize(PaneResize),
}

/// `pane.move`, `pane.swap`, `pane.resize`: the owner at the board arranges herdr's panes,
/// herd's own or not. The intent's act check lets only the owner on the web through;
/// then [`arrange_work`].
pub(crate) async fn arrange(h: &ExecHandle, cmd: Command, kind: CommandKind) -> Ran {
    let params = params_of(&cmd);
    let ask = match kind {
        CommandKind::PaneMove => PaneMove::from_map(params.clone()).map(Arrange::Move),
        CommandKind::PaneSwap => PaneSwap::from_map(params.clone()).map(Arrange::Swap),
        _ => PaneResize::from_map(params.clone()).map(Arrange::Resize),
    };
    let Ok(ask) = ask else {
        return Ran::Ended;
    };
    let prepared = h.prepare(kind, &params, None).await;
    let Some(run) = intent(h, kind, &cmd.id, params, prepared).await else {
        return Ran::Ended;
    };
    let end = tokio::select! {
        r = arrange_work(h, &ask) => r,
        _ = h.cancelled() => { h.note_cancelled(&cmd.id); End::Unknown("shutdown".into()) }
    };
    finish(h, run, kind, None, end).await;
    Ran::Ended
}

/// herdr is asked with `pane.get` (a listing call), within [`gate::FRESH`], that each pane
/// the command names (`pane`, and `target` when given) is there now: a pane id herdr does not
/// have ends `failed` (`no_pane`), and nothing is guessed. A move also needs its tab
/// (`tab.get`; `no_tab` otherwise) in the pane's own workspace (`other_workspace`: herdr gives a
/// pane that changes workspace a new id, which would break herd's bindings) and a target that
/// is a pane of that tab (`target_not_in_tab`). Only then the one herdr call. herdr's
/// `changed: false` ends the command `failed` with herdr's reason (`same_tab`, `zoomed_tab`,
/// `same_pane`, `cross_tab`, `not_found`, `no_neighbor`), except a resize that changed
/// nothing (`unchanged`), which is `done` with `changed: false`. This path never reads a
/// pane's screen or processes, types, renames or closes anything, and changes no row.
async fn arrange_work(h: &ExecHandle, ask: &Arrange) -> End {
    let deps = &h.inner.deps;
    let pane = match ask {
        Arrange::Move(p) => p.pane.as_str(),
        Arrange::Swap(p) => p.pane.as_str(),
        Arrange::Resize(p) => p.pane.as_str(),
    };
    let failed = |reason: &str, why: String| {
        End::Failed(reason.to_string(), json!({ "pane": pane, "why": why }))
    };
    let Some(client) = deps.herdr.client() else {
        return failed("herdr_unavailable", "herdr is not connected".into());
    };
    if deps.herdr.readonly() {
        return failed(
            "herdr_readonly",
            "another herd instance acts on this herdr".into(),
        );
    }
    let target = match ask {
        Arrange::Move(p) => p.target.as_deref(),
        Arrange::Swap(p) => Some(p.target.as_str()),
        Arrange::Resize(_) => None,
    };
    let info = match pane_now(&client, pane).await {
        Ok(i) => i,
        Err((reason, why)) => return failed(reason, why),
    };
    let target_info = match target {
        Some(t) => match pane_now(&client, t).await {
            Ok(i) => Some(i),
            Err((reason, why)) => return failed(reason, why),
        },
        None => None,
    };
    match ask {
        Arrange::Move(p) => {
            let tab = match client.tab_get(&p.tab).await {
                Ok(t) => t,
                Err(e) if e.is_not_found() => {
                    return failed("no_tab", format!("herdr has no tab {} now", p.tab));
                }
                Err(e) => return failed("herdr_error", format!("tab.get {}: {e}", p.tab)),
            };
            if tab.workspace_id != info.workspace_id {
                return failed(
                    "other_workspace",
                    format!(
                        "tab {} is in workspace {}, pane {pane} in {}: herdr would give the pane \
                         a new id",
                        p.tab, tab.workspace_id, info.workspace_id
                    ),
                );
            }
            if let Some(t) = &target_info {
                if t.tab_id != p.tab {
                    return failed(
                        "target_not_in_tab",
                        format!("pane {} is in tab {}, not {}", t.pane_id, t.tab_id, p.tab),
                    );
                }
            }
            let params = PaneMoveParams {
                pane_id: pane.to_string(),
                destination: PaneMoveDestination::Tab {
                    tab_id: p.tab.clone(),
                    target_pane_id: p.target.clone(),
                    split: SplitDirection::from_wire(p.split.as_str()),
                    ratio: p.ratio,
                },
                focus: false,
            };
            match client.pane_move(&params).await {
                Ok(r) if r.changed => {
                    End::Done(json!({ "pane": pane, "tab": p.tab, "changed": true }))
                }
                Ok(r) => {
                    let why = herdr_reason(r.reason.as_ref().map(|r| r.as_str()));
                    failed(why, format!("herdr moved nothing ({why})"))
                }
                Err(e) if e.is_outcome_unknown() => End::Unknown(format!("pane.move: {e}")),
                Err(e) => failed("herdr_error", format!("pane.move: {e}")),
            }
        }
        Arrange::Swap(p) => {
            match client
                .pane_swap(&PaneSwapParams::explicit(pane, p.target.as_str()))
                .await
            {
                Ok(r) if r.changed => {
                    End::Done(json!({ "pane": pane, "target": p.target, "changed": true }))
                }
                Ok(r) => {
                    let why = herdr_reason(r.reason.as_ref().map(|r| r.as_str()));
                    failed(why, format!("herdr swapped nothing ({why})"))
                }
                Err(e) if e.is_outcome_unknown() => End::Unknown(format!("pane.swap: {e}")),
                Err(e) => failed("herdr_error", format!("pane.swap: {e}")),
            }
        }
        Arrange::Resize(p) => {
            let params = PaneResizeParams {
                pane_id: Some(pane.to_string()),
                direction: PaneDirection::from_wire(p.direction.as_str()),
                amount: Some(p.amount),
            };
            let done = |changed: bool| {
                End::Done(json!({
                    "pane": pane,
                    "direction": p.direction.as_str(),
                    "amount": p.amount,
                    "changed": changed,
                }))
            };
            match client.pane_resize(&params).await {
                Ok(r) if r.changed => done(true),
                Ok(r) => match herdr_reason(r.reason.as_ref().map(|r| r.as_str())) {
                    "unchanged" => done(false),
                    why => failed(why, format!("herdr resized nothing ({why})")),
                },
                Err(e) if e.is_outcome_unknown() => End::Unknown(format!("pane.resize: {e}")),
                Err(e) => failed("herdr_error", format!("pane.resize: {e}")),
            }
        }
    }
}

/// The reason herdr gave for `changed: false` (`unchanged` when it gave none).
fn herdr_reason(reason: Option<&str>) -> &str {
    reason.filter(|r| !r.is_empty()).unwrap_or("unchanged")
}

/// `pane.get` of `pane`, asked again while herdr answers more slowly than [`gate::FRESH`]:
/// the pane as herdr has it now. Err: the reason and why.
async fn pane_now(client: &Client, pane: &str) -> Result<PaneInfo, (&'static str, String)> {
    for _ in 0..gate::FRESH_TRIES {
        let t0 = std::time::Instant::now();
        let got = client.pane_get(pane).await;
        if t0.elapsed() > gate::FRESH {
            continue;
        }
        return match got {
            Ok(info) if info.pane_id != pane => Err((
                "herdr_error",
                format!("herdr answered pane.get {pane} with pane {}", info.pane_id),
            )),
            Ok(info) => Ok(info),
            Err(e) if e.is_not_found() => Err(("no_pane", format!("herdr has no pane {pane} now"))),
            Err(e) => Err(("herdr_error", format!("pane.get {pane}: {e}"))),
        };
    }
    Err((
        "herdr_slow",
        format!(
            "herdr answered pane.get {pane} more slowly than {} ms {} times",
            gate::FRESH.as_millis(),
            gate::FRESH_TRIES
        ),
    ))
}

// ------------------------------------------------------------------ typing acts

/// Another `session.wake` of the same session that this one merges into (T4): one typed in
/// this command's resting period (finished `done` and typed after this command was made),
/// or an older one still waiting.
fn wake_merges_into(view: &View<'_>, cmd: &Command, sid: &str) -> Option<String> {
    let rows = view
        .commands(&CommandFilter::of_session(sid, CommandKind::SessionWake))
        .ok()?;
    rows.into_iter()
        .filter(|c| c.id != cmd.id)
        .find(|c| {
            let typed = c.status == CommandStatus::Done
                && c.result
                    .as_ref()
                    .is_some_and(|r| herd_store::model::reached_agent(&r.to_value()))
                && c.finished_at.is_some_and(|at| at >= cmd.created_at);
            let older_waiting =
                matches!(c.status, CommandStatus::Approved | CommandStatus::Running)
                    && (c.created_at, c.id.as_str()) < (cmd.created_at, cmd.id.as_str());
            typed || older_waiting
        })
        .map(|c| c.id)
}

/// The text a typing act gives the agent: a reply's own words, else the rendered template.
fn text_of(kind: CommandKind, cmd: &Command, params: &Map<String, Value>) -> Option<String> {
    match kind {
        CommandKind::PaneReply => params
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => cmd.rendered.clone(),
    }
}

/// Which open `blocked` incidents a typing act may pass.
fn pass_of(kind: CommandKind) -> Pass {
    match kind {
        CommandKind::PaneReply | CommandKind::SessionWake => Pass::PastAsk,
        _ => Pass::Strict,
    }
}

/// Whether a hook may carry this act's text (harness.md section 5): the nudges, a wake, and
/// a reply, except one that starts with `/`, a command for the harness's own input box,
/// which only typing runs.
pub(crate) fn hook_kind(kind: CommandKind, text: &str) -> bool {
    match kind {
        CommandKind::PaneReply => !text.trim_start().starts_with('/'),
        CommandKind::SessionWake
        | CommandKind::NudgeContinue
        | CommandKind::NudgeReport
        | CommandKind::NudgeCi
        | CommandKind::NudgeConflict
        | CommandKind::NudgeComments => true,
        _ => false,
    }
}

/// `pane.reply`, `session.wake`, `nudge.continue`, `nudge.report`: the stored text once
/// through the gate. Held before intent while the pane is in use; after intent a step the
/// gate holds ends `failed` (`busy`) with nothing typed. While herd's waiter of the session
/// is connected (a harness that takes messages through its hooks), the text goes to the
/// waiter instead and nothing is typed; when no waiter takes it, it is typed as before.
pub(crate) async fn typed(h: &ExecHandle, cmd: Command, kind: CommandKind) -> Ran {
    let deps = &h.inner.deps;
    let params = params_of(&cmd);
    let Some(sid) = session_param(&params) else {
        return Ran::Ended;
    };
    let text = text_of(kind, &cmd, &params);
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return Ran::Ended;
    };
    let pass = pass_of(kind);
    // T4: one typing step per session at a time.
    let lock = h.session_lock(&sid);
    let _typing = lock.lock().await;
    let prepared = h.prepare(kind, &params, None).await;
    let go = would_go(h, kind, &cmd.id, &params, &prepared).await;
    // T4 and T7 for a wake, read before anything is asked of herdr.
    let (merged, read) = if kind == CommandKind::SessionWake {
        let (c2, s2) = (cmd.clone(), sid.clone());
        deps.store
            .read(move |v| {
                Ok::<_, herd_store::Error>((
                    wake_merges_into(v, &c2, &s2),
                    v.first_news(&s2)?.is_none(),
                ))
            })
            .await
            .unwrap_or((None, false))
    } else {
        (None, false)
    };
    let s2 = sid.clone();
    let Ok(Some(row)) = deps.store.read(move |v| v.session(&s2)).await else {
        return Ran::Ended;
    };
    // A hook carries it when herd's waiter of the session is connected now: then only T1
    // and a resting agent are checked, never the screen, since nothing is typed.
    let by_hook = hook_kind(kind, &text) && h.hook_delivers(&row.harness) && h.waiting(&sid);
    if go && merged.is_none() && !read {
        let pre = if by_hook {
            gate::hook_precheck(h, &row, pass).await
        } else {
            gate::precheck_for(h, &row, pass).await
        };
        match pre {
            Pre::Ready { .. } => {}
            Pre::Held(_) => {
                // T3: stays approved; retried on each new poll until it expires
                // (record_intent expires it when its time passed).
                if cmd.expires_at.is_none_or(|at| at > h.now()) {
                    return Ran::Held;
                }
            }
            // Never typed: the intent ends it, or the step below refuses it.
            Pre::Refused(_) => {}
        }
    }
    let Some(run) = intent(h, kind, &cmd.id, params, prepared).await else {
        return Ran::Ended;
    };
    let work = async {
        if let Some(other) = merged {
            return End::Done(json!({ "session": sid, "typed": false, "merged_into": other }));
        }
        if kind == CommandKind::SessionWake {
            // T7: the news may have been read while the command waited.
            let s3 = sid.clone();
            let none = deps
                .store
                .read(move |v| v.first_news(&s3))
                .await
                .map(|e| e.is_none())
                .unwrap_or(false);
            if none {
                return End::Done(json!({ "session": sid, "typed": false, "already_read": true }));
            }
        }
        let s3 = sid.clone();
        let Ok(Some(fresh)) = deps.store.read(move |v| v.session(&s3)).await else {
            return End::Failed("session_row".into(), json!({ "session": sid }));
        };
        if by_hook {
            match gate::hook_once(h, &fresh, &text, pass).await {
                Hooked::Woke => {
                    return End::Done(json!({ "session": sid, "typed": false, "hook": "wait" }))
                }
                Hooked::Held(why) => {
                    return End::Failed("busy".into(), json!({ "session": sid, "why": why }))
                }
                Hooked::NoTurn(why) => return End::Unknown(why),
                // No waiter took it: typed below, as without hooks.
                Hooked::Gone => {}
            }
        }
        match gate::type_once_for(h, &fresh, &text, pass).await {
            Typed::Typed => End::Done(json!({ "session": sid, "typed": true })),
            Typed::Held(why) if why == "no_composer" => {
                End::Failed("no_composer".into(), json!({ "session": sid, "why": why }))
            }
            Typed::Held(why) => End::Failed("busy".into(), json!({ "session": sid, "why": why })),
            Typed::Unknown(why) => End::Unknown(why),
        }
    };
    let end = tokio::select! {
        r = work => r,
        _ = h.cancelled() => { h.note_cancelled(&cmd.id); End::Unknown("shutdown".into()) }
    };
    finish(h, run, kind, Some(&sid), end).await;
    Ran::Ended
}

/// `session.deliver` from the stop hook, at the end of a turn (harness.md section 5): the
/// oldest typing act herd has approved for the session and not run yet, through every check
/// of [`typed`] but the screen's (Claude has not stopped yet, so herdr still says `working`),
/// goes to the hook, which blocks the stop with it, and herd notes the block so that it
/// gives nothing at the next stop. Nothing when another typing step holds the session for
/// more than a moment (T4), or when no act passes its checks now. herd's waiter, started by
/// the same stop, takes nothing meanwhile: it carries a message only to a resting session.
/// If herdd cannot write it to the hook, it is typed instead, through the whole gate; if
/// herdd never says whether it wrote it, it ends `unknown`.
pub(crate) async fn at_stop(
    h: &ExecHandle,
    sid: String,
    tx: tokio::sync::oneshot::Sender<crate::Handoff>,
) {
    let deps = &h.inner.deps;
    let lock = h.session_lock(&sid);
    // T4: a typing step of the session may be checking it this moment; the stop hook does
    // not wait long for it.
    let Ok(_typing) = tokio::time::timeout(Duration::from_millis(250), lock.lock()).await else {
        return;
    };
    let s2 = sid.clone();
    let mut waiting = deps
        .store
        .read(move |v| {
            v.commands(&CommandFilter {
                session: Some(s2),
                statuses: vec![CommandStatus::Approved],
                ..CommandFilter::default()
            })
        })
        .await
        .unwrap_or_default();
    waiting.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    for cmd in waiting {
        let Ok(kind) = CommandKind::parse(&cmd.kind) else {
            continue;
        };
        let params = params_of(&cmd);
        if session_param(&params).as_deref() != Some(sid.as_str()) {
            continue;
        }
        let Some(text) =
            text_of(kind, &cmd, &params).filter(|t| !t.trim().is_empty() && hook_kind(kind, t))
        else {
            continue;
        };
        if cmd.expires_at.is_some_and(|at| at <= h.now()) {
            continue;
        }
        let pass = pass_of(kind);
        let prepared = h.prepare(kind, &params, None).await;
        if !would_go(h, kind, &cmd.id, &params, &prepared).await {
            continue;
        }
        if kind == CommandKind::SessionWake {
            // T4 and T7: a wake merged into another, or whose news was read, is left to
            // the executor, which ends it so.
            let (c2, s3) = (cmd.clone(), sid.clone());
            let skip = deps
                .store
                .read(move |v| {
                    Ok::<_, herd_store::Error>(
                        wake_merges_into(v, &c2, &s3).is_some() || v.first_news(&s3)?.is_none(),
                    )
                })
                .await
                .unwrap_or(true);
            if skip {
                continue;
            }
        }
        if gate::t1(deps, &sid, pass).await.is_err() {
            continue;
        }
        let Some(run) = intent(h, kind, &cmd.id, params, prepared).await else {
            continue;
        };
        let (ack, acked) = tokio::sync::oneshot::channel();
        // A hook that went before herdd asked drops the hand-off at once (`acked` fails).
        let _ = tx.send((text.clone(), ack));
        let end = match tokio::time::timeout(Duration::from_secs(10), acked).await {
            Ok(Ok(true)) => {
                h.note_blocked_stop(&sid);
                gate::turn_started(deps, &sid).await;
                End::Done(json!({ "session": sid, "typed": false, "hook": "stop" }))
            }
            Err(_) => {
                // The hook may have blocked the stop with it: counted as a block.
                h.note_blocked_stop(&sid);
                End::Unknown("herdd did not say whether the hook got it".into())
            }
            // The hook never had it: typed through the whole gate, as without hooks.
            Ok(_) => type_after_stop(h, &sid, &text, pass).await,
        };
        finish(h, run, kind, Some(&sid), end).await;
        return;
    }
}

/// A message the stop hook did not take, typed through the whole gate once Claude has
/// stopped: the gate holds it while herdr still says `working`, for up to `start_timeout_ms`.
async fn type_after_stop(h: &ExecHandle, sid: &str, text: &str, pass: Pass) -> End {
    let deps = &h.inner.deps;
    let mut deadline = None;
    loop {
        let s3 = sid.to_string();
        let Ok(Some(fresh)) = deps.store.read(move |v| v.session(&s3)).await else {
            return End::Failed("session_row".into(), json!({ "session": sid }));
        };
        let deadline = *deadline.get_or_insert_with(|| {
            let wait = deps
                .profile
                .borrow()
                .manifests
                .get(&fresh.harness)
                .map_or(5000, |m| m.wake.start_timeout_ms);
            tokio::time::Instant::now() + Duration::from_millis(wait)
        });
        match gate::type_once_for(h, &fresh, text, pass).await {
            Typed::Typed => return End::Done(json!({ "session": sid, "typed": true })),
            Typed::Held(why) if why == "no_composer" => {
                return End::Failed("no_composer".into(), json!({ "session": sid, "why": why }))
            }
            Typed::Held(why) if tokio::time::Instant::now() >= deadline => {
                return End::Failed("busy".into(), json!({ "session": sid, "why": why }))
            }
            Typed::Held(_) => tokio::time::sleep(deps.timings.turn_poll).await,
            Typed::Unknown(why) => return End::Unknown(why),
        }
    }
}

// -------------------------------------------------------------- session.restart

/// `session.restart`: a live row herd bound is closed first (as `session.close` closes it,
/// without ending the row), then the row starts again in place (`Tx::restart_session`) in a
/// new pane with the harness's resume arguments and no prompt. A `lost` row is started only.
/// A restored row gets here only while herd holds it for this restart (profile.md section 5,
/// "Sandbox"): its pane is closed without typing, and herd's hold ends as the row starts
/// again. The act check refuses any other restored row (`in_use`).
pub(crate) async fn restart(h: &ExecHandle, cmd: Command) -> Ran {
    let deps = &h.inner.deps;
    let kind = CommandKind::SessionRestart;
    let params = params_of(&cmd);
    let Some(sid) = session_param(&params) else {
        return Ran::Ended;
    };
    let lock = h.session_lock(&sid);
    let typing = lock.lock().await;
    let prepared = h.prepare(kind, &params, None).await;
    let go = would_go(h, kind, &cmd.id, &params, &prepared).await;
    let s2 = sid.clone();
    let (row, blocked, held) = match deps
        .store
        .read(move |v| {
            Ok::<_, herd_store::Error>((
                v.session(&s2)?,
                v.open_blocked(&s2)?,
                v.held_for_restart(&s2)?,
            ))
        })
        .await
    {
        Ok((Some(r), b, held)) => (r, b.is_some(), held),
        _ => return Ran::Ended,
    };
    let live = row.state == SessionState::Live;
    // herd types nothing into a session it holds for this restart: the pane is closed.
    let mut forced = blocked || held;
    if go && live && !forced {
        match gate::precheck(h, &row).await {
            Pre::Ready { .. } => {}
            Pre::Held(_) => {
                if cmd.expires_at.is_none_or(|at| at > h.now()) {
                    return Ran::Held;
                }
            }
            // No verified exit for this version: the pane is closed at once.
            Pre::Refused(_) => forced = true,
        }
    }
    let version = prepared.versions.get(&row.harness).cloned();
    let Some(run) = intent(h, kind, &cmd.id, params, prepared).await else {
        return Ran::Ended;
    };
    let mut steps: Vec<Value> = Vec::new();
    let work = async {
        if live {
            match close::close_work(h, &sid, forced).await {
                Done::Closed { forced } => steps.push(json!({ "closed": { "forced": forced } })),
                Done::Failed { reason, result, .. } => {
                    return start::Result_ {
                        end: End::Failed(reason, result.unwrap_or_else(|| json!({}))),
                        row: Row::Keep,
                        notice: None,
                    }
                }
                Done::Unknown(why) => {
                    return start::Result_ {
                        end: End::Unknown(why),
                        row: Row::Keep,
                        notice: None,
                    }
                }
            }
        }
        // The row starts again in place: `starting`, unbound, its version probed now.
        let (s3, v3) = (sid.clone(), version.clone());
        let again = deps
            .store
            .write(Origin::herdd(), move |tx| {
                let Some(s) = tx.session(&s3)? else {
                    return Ok::<_, herd_store::Error>(None);
                };
                let how = match s.state {
                    SessionState::Live => Restart::Restart,
                    SessionState::Lost => Restart::Resume,
                    _ => return Ok(None),
                };
                // herd's own hold waited for this start: it ends as the row starts again, in
                // the mode herd started it in before herdr restored it.
                let herds = tx.held_for_restart(&s3)?;
                let perm = match herds {
                    true => tx.start_perm(&s3)?,
                    false => s.perm.as_deref().and_then(|p| PermMode::parse(p).ok()),
                };
                tx.restart_session(&s3, how, perm, s.model.clone())?;
                if herds {
                    tx.hand_back(&s3, None)?;
                }
                tx.update_session(
                    &s3,
                    SessionPatch {
                        harness_version: Some(v3),
                        ..SessionPatch::default()
                    },
                    "probed for the restart",
                )?;
                Ok(Some(s.role.clone()))
            })
            .await;
        let role = match again {
            Ok(Some(r)) => r.and_then(|r| Role::parse(&r).ok()),
            _ => {
                return start::Result_ {
                    end: End::Failed("state".into(), json!({ "session": sid, "steps": steps })),
                    row: Row::Keep,
                    notice: None,
                }
            }
        };
        let Some(role) = role else {
            return start::Result_ {
                end: End::Failed("state".into(), json!({ "session": sid })),
                row: Row::Exited,
                notice: None,
            };
        };
        steps.push(json!("restarted"));
        start::steps_of(h, &cmd.id, &sid, role, None, None, &mut steps).await
    };
    let res = tokio::select! {
        r = work => r,
        _ = h.cancelled() => {
            h.note_cancelled(&cmd.id);
            start::Result_ { end: End::Unknown("shutdown".into()), row: Row::Keep, notice: None }
        }
    };
    drop(typing);
    let (s4, cid) = (sid.clone(), cmd.id.clone());
    let unknown = matches!(res.end, End::Unknown(_));
    let shutdown = matches!(&res.end, End::Unknown(r) if r == "shutdown");
    let reason_text = match &res.end {
        End::Failed(r, _) | End::Unknown(r) => r.clone(),
        End::Done(_) => String::new(),
    };
    let oc = match res.end {
        End::Done(v) => Outcome::Done { result: Some(v) },
        End::Failed(r, v) => Outcome::Failed {
            reason: r,
            result: Some(v),
        },
        End::Unknown(r) => Outcome::Unknown { reason: r },
    };
    let (row_end, mut notice) = (res.row, res.notice);
    let profile = deps.profile.borrow().clone();
    let _ = deps
        .store
        .finish_with(run, oc, move |tx, _| {
            // A restart that failed after the close (or of a lost row) ends the row `lost`,
            // not `exited`: it can be restarted again, and the notice gives the resume line
            // to run by hand.
            if row_end == Row::Exited {
                if let Some(s) = tx.session(&s4)? {
                    if !matches!(s.state, SessionState::Exited | SessionState::Lost) {
                        tx.end_session(
                            &s4,
                            SessionEnd::Lost,
                            &format!("restart failed: {reason_text}"),
                        )?;
                    }
                    let line = resume_line(&profile, &s)
                        .map(|l| format!("; to resume it by hand, run: {l}"))
                        .unwrap_or_default();
                    let head = notice
                        .take()
                        .unwrap_or_else(|| format!("session.restart {cid} failed ({reason_text})"));
                    notice = Some(format!(
                        "{head}. The session is lost and can be restarted again{line}"
                    ));
                }
            }
            let text = match (&notice, unknown && !shutdown) {
                (Some(n), _) => Some(n.clone()),
                (None, true) => Some(format!(
                    "session.restart {cid} ended unknown ({reason_text}); it is never retried: \
                     look at the pane"
                )),
                _ => None,
            };
            if let Some(text) = text {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .subject(Subject::session(&s4))
                        .field("kind", if unknown { "unknown" } else { "restart_failed" })
                        .field("text", text),
                )?;
            }
            Ok(())
        })
        .await;
    Ran::Ended
}

/// The resume line of a session as the board shows it (`sessions.list` `resume`), as one
/// shell line: each argument quoted when it holds anything but plain characters.
fn resume_line(profile: &ActiveProfile, s: &Session) -> Option<String> {
    let hs = s.harness_session_id.clone()?;
    let argv = profile
        .manifests
        .get(&s.harness)?
        .resume_line(&herd_profile::harness::Vars {
            harness_session: Some(hs),
            harness_session_path: s.harness_session_path.clone(),
            name: s.name.clone(),
            herd_session: Some(s.id.clone()),
            model: s.model.clone(),
            ..Default::default()
        })?;
    let plain = |a: &str| {
        !a.is_empty()
            && a.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c))
    };
    Some(
        argv.iter()
            .map(|a| {
                if plain(a) {
                    a.clone()
                } else {
                    format!("'{}'", a.replace('\'', "'\\''"))
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    )
}

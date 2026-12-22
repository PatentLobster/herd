//! The act check: [`submit_check`] and [`decide_for`]. Neither does I/O: every fact that
//! needs a process or herdr is resolved first into [`Prepared`], so both run inside
//! `store.read` or `record_intent`'s closure.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use herd_profile::files::{LaneItem, PolicyToml};
use herd_profile::files::{RoleCfg, Roles};
use herd_profile::harness::{self, Manifest, PromptMode};
use herd_profile::paths::LanePr;
use herd_profile::policy::{
    self, Caller, DecideInput, Decision, GrantView, Spent, Subject, SwitchView,
};
use herd_profile::rights;
use herd_profile::template::{self, ContractCtx};
use herd_profile::ActiveProfile;
use herd_protocol::act::{ActFacts, CheckCaller, Refusal, HERDR_UNAVAILABLE};
use herd_protocol::kinds::{
    Nudge, PaneFocus, PaneMove, PaneReply, PaneResize, PaneSwap, PrSessionStart, SessionClose,
    SessionRestart, SessionStart, SessionWake,
};
use herd_protocol::{
    ActorKind, Channel, CommandKind, CommandStatus, ErrorCode, GuardMode, Home, IncidentKind,
    ItemState, Ms, PermMode, Role, SessionState,
};
use herd_store::model::{Command, CommandFilter, Item, Redecision, Session, SessionFilter};
use herd_store::{IntentCheck, View};
use serde_json::{Map, Value};

use crate::Composer;

/// Pre-resolved I/O facts.
#[derive(Clone, Debug)]
pub struct Prepared {
    /// harness → version found.
    pub versions: BTreeMap<String, String>,
    /// `wt` has a worktree for the item's branch (None: not asked).
    pub worktree_exists: Option<bool>,
    /// I14: another instance acts on this herdr.
    pub readonly: bool,
    /// `session.start`: the session id fixed at submit.
    pub session_id: Option<String>,
    /// Now.
    pub now: Ms,
    /// `HERD_HOME`, for `{contract_file}` (an addition to the plan's sketch: the first
    /// prompt names `Home::contract_file(session_id)`).
    pub home: Home,
    /// When the herdr lifetime that answers began (`HerdrAccess::connected_since`); None
    /// while herdr is not connected.
    pub connected_since: Option<Ms>,
    /// herdr is connected and outside the reconnect grace (`HerdrAccess::settled`): the
    /// stored bindings of earlier herdr lifetimes count again ([`Prepared::binding_current`]).
    pub settled: bool,
    /// The terminal ids herdr has listed since herdd connected (`HerdrAccess::terminals`): a
    /// row bound to one of them is bound in this herdr lifetime.
    pub terminals: Arc<BTreeSet<String>>,
    /// `session.start` with `resume`: the harness session references of the agents herdr
    /// lists now (`agent_session.value` → the pane), read fresh by one `agent.list`. None when
    /// not asked, or when herdr did not answer.
    pub live_harness_sessions: Option<BTreeMap<String, String>>,
    /// `worktree.remove`: the row `wt ls` printed for the session's worktree (`Ok(None)`: `wt`
    /// lists none there; `Err`: `wt` gave no answer). None when not asked.
    pub worktree_row: Option<Result<Option<Value>, String>>,
    /// `worktree.remove`: the item's merged pull request's head is an ancestor of the
    /// worktree's head (a commit after the merge). None when not asked or not known.
    pub worktree_pr_before_head: Option<bool>,
}

impl Prepared {
    /// The row's stored binding belongs to the herdr that answers (the rule of
    /// [`crate::gate::binding_current`], on prepared facts): herdr settled outside the reconnect
    /// grace, or the row bound in this lifetime: since herdd connected, or to a terminal herdr
    /// has listed since. A row bound before a herdd restart is current as soon as herdr lists
    /// its terminal again; the executor still confirms its agent before it acts.
    pub fn binding_current(&self, row: &Session) -> bool {
        let this_lifetime = match (self.connected_since, row.bound_at) {
            (Some(since), Some(bound)) => bound >= since,
            _ => false,
        } || row
            .terminal_id
            .as_ref()
            .is_some_and(|t| self.terminals.contains(t));
        self.connected_since.is_some() && (self.settled || this_lifetime)
    }
}

pub(crate) fn refuse(
    code: ErrorCode,
    reason: &str,
    message: impl Into<String>,
    stored: bool,
) -> Refusal {
    Refusal {
        code,
        reason: reason.to_string(),
        message: message.into(),
        stored,
    }
}

pub(crate) fn not_allowed(message: impl Into<String>) -> Refusal {
    refuse(ErrorCode::Refused, "not_allowed", message, true)
}

/// The caller as [`rights::may`] sees it.
pub(crate) fn who(caller: &CheckCaller, own_item: bool, plans_it: bool) -> rights::Who {
    rights::Who {
        actor: caller.actor,
        role: caller.role,
        own_item,
        plans_it,
    }
}

/// Whether the calling session is the planner of `plan`.
fn plans(view: &View<'_>, caller: &CheckCaller, plan: &str) -> Result<bool, Refusal> {
    match (&caller.session, caller.role) {
        (Some(s), Some(Role::Planner)) => Ok(view
            .plans_of_planner(s)
            .map_err(store_err)?
            .iter()
            .any(|pl| pl.id == plan)),
        _ => Ok(false),
    }
}

/// Whether the command is a start of an item (`session.start`, `dispatch.next`) that ran to
/// an end: `done`, `failed` or `unknown`.
fn start_ran(c: &Command) -> bool {
    matches!(
        CommandKind::parse(&c.kind),
        Ok(CommandKind::SessionStart | CommandKind::DispatchNext)
    ) && matches!(
        c.status,
        CommandStatus::Done | CommandStatus::Failed | CommandStatus::Unknown
    )
}

/// The start that ended last among `starts`. Last is by when a start ended, not by when it
/// was asked for: a card may be approved long after a newer start has run.
fn ended_last<'a>(starts: impl Iterator<Item = &'a Command>) -> Option<&'a Command> {
    starts.max_by(|a, b| {
        let ended = |c: &Command| c.finished_at.unwrap_or(c.created_at);
        (ended(a), a.created_at, &a.id).cmp(&(ended(b), b.created_at, &b.id))
    })
}

/// The last start of an item that ran to an end: of its `session.start` and `dispatch.next`
/// commands that ended `done`, `failed` or `unknown`, the one that ended last ([`ended_last`]).
pub(crate) fn last_start_run(commands: &[Command]) -> Option<&Command> {
    ended_last(commands.iter().filter(|c| start_ran(c)))
}

/// Whether the command is a start of an item (`session.start`, `dispatch.next`) that began
/// to run and lost herdr before an `agent.start` of it launched anything: `failed`, reason
/// `herdr_unavailable` ([`HERDR_UNAVAILABLE`]). The start put no agent anywhere. What it had
/// done by then stays: a worktree it made, and the branch it rendered for that worktree and
/// recorded on the item.
pub(crate) fn start_met_outage(c: &Command) -> bool {
    matches!(
        CommandKind::parse(&c.kind),
        Ok(CommandKind::SessionStart | CommandKind::DispatchNext)
    ) && c.status == CommandStatus::Failed
        && c.reason.as_deref() == Some(HERDR_UNAVAILABLE)
}

/// Whether `worktree` is among the steps the start took: it made the worktree of its item's
/// branch, or `wt` answered with the one the branch had.
fn took_worktree_step(c: &Command) -> bool {
    c.result.as_ref().is_some_and(|r| {
        r.to_value()["steps"]
            .as_array()
            .is_some_and(|steps| steps.iter().any(|s| s == "worktree"))
    })
}

/// Whether the worktree of the item's branch is one a start of the item itself left behind
/// when it met a herdr outage ([`start_met_outage`]): `worktree` is among the steps that
/// start took, and no start of the item has run anywhere since. No agent was ever started
/// there, so the next start of the item runs in it (`wt` answers with the worktree a branch
/// has). Refusing that start (`worktree_exists`) made the outage cost the item its start.
///
/// A start that met an outage and took no `worktree` step started no agent and made no
/// worktree, so it is passed over: herdr may go away twice in a row, and the worktree the
/// first of those starts left is still the item's to use. Every other start that ran to an
/// end counts, and the one of them that ended last decides.
///
/// Not when that start was itself let past the worktree check by `force` or `resume`: the
/// worktree may have been there before it, with someone's work in it.
fn left_by_an_outage(view: &View<'_>, item: &str) -> herd_store::Result<bool> {
    let commands = view.commands(&CommandFilter {
        item: Some(item.to_string()),
        ..CommandFilter::default()
    })?;
    let left_nothing = |c: &Command| start_met_outage(c) && !took_worktree_step(c);
    let last = ended_last(commands.iter().filter(|c| start_ran(c) && !left_nothing(c)));
    let Some(c) = last.filter(|c| start_met_outage(c)) else {
        return Ok(false);
    };
    // `c` met an outage and was not passed over, so `worktree` is among its steps.
    let params = c.params.to_value();
    let checked = params.get("force").and_then(Value::as_bool) != Some(true)
        && params.get("resume").is_none_or(Value::is_null);
    Ok(checked)
}

fn store_err(e: herd_store::Error) -> Refusal {
    match e {
        herd_store::Error::NotFound { what, key } => refuse(
            ErrorCode::NotFound,
            "not_found",
            format!("no {what} {key}"),
            false,
        ),
        other => refuse(ErrorCode::Internal, "store", other.to_string(), false),
    }
}

/// The role's entry of the acknowledged profile, else the compiled default.
pub(crate) fn role_cfg(profile: &ActiveProfile, role: Role) -> RoleCfg {
    match &profile.profile {
        Some(p) => p.roles.get(role).clone(),
        None => Roles::default().get(role).clone(),
    }
}

/// Who submitted a stored command, as the act check sees it.
pub(crate) fn caller_of(cmd: &Command, view: &View<'_>) -> CheckCaller {
    let actor = ActorKind::parse(&cmd.actor_kind).unwrap_or(ActorKind::Local);
    let session = (actor == ActorKind::Session).then(|| cmd.actor_id.clone());
    let role = session
        .as_ref()
        .and_then(|s| view.session(s).ok().flatten())
        .and_then(|s| s.role)
        .and_then(|r| Role::parse(&r).ok());
    CheckCaller {
        actor,
        session,
        role,
        owner_web: actor == ActorKind::Owner && cmd.channel == Channel::Web.as_str(),
        rule: (actor == ActorKind::Rule).then(|| cmd.actor_id.clone()),
    }
}

/// The decision right before herd acts, for a stored command of any kind, on every path
/// that acts: the typing acts, `session.restart` and `rule.exec` ([`crate::acts`]),
/// `session.close` ([`crate::close`]) and every start, which is `session.start`,
/// `dispatch.next`, `pr_session.start` and `review.start` ([`crate::start`]). There is one
/// rule and this is the one place that applies it, so no kind and no path has a copy of its
/// own.
///
/// It runs the full `decide()` again for the command as its submitter sent it (data.md
/// section 7) and gives the answer, with what the command's row says of the decision that
/// let it run (who approved it, at which level, with which trace), to
/// [`policy::at_intent`]. So a command herd approved by itself at `auto` goes back to
/// waiting once its level is lower, and one the owner approved keeps running at `click`.
/// While herd is paused nothing acts (I5): the command goes back with reason `paused` and
/// keeps its stored level, as the store's own pause check leaves it.
pub(crate) fn decide_at_intent(
    kind: CommandKind,
    cmd: &Command,
    facts: &ActFacts,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    now: Ms,
) -> IntentCheck {
    // An unreadable pause row counts as paused (fail closed).
    if view.paused().unwrap_or(true) {
        return IntentCheck::BackToSuggested {
            reason: "paused".into(),
            again: Redecision::keep(),
        };
    }
    let d = decide_for(kind, facts, caller, view, profile, now);
    let trace = cmd.trace.as_ref().map(|t| t.to_value());
    let stored = policy::Stored {
        approved_by: cmd.approver(),
        level: cmd
            .level
            .as_deref()
            .and_then(|l| herd_protocol::Level::parse(l).ok()),
        trace: trace.as_ref(),
    };
    match policy::at_intent(kind, &stored, &d) {
        policy::AtIntent::Go => IntentCheck::Go,
        policy::AtIntent::Back {
            reason,
            level,
            trace,
        } => IntentCheck::BackToSuggested {
            reason,
            again: Redecision { level, trace },
        },
        policy::AtIntent::Refuse(reason) => IntentCheck::Refuse { reason },
    }
}

/// The intent's checks for a stored command of `kind`: the act check again, then
/// [`decide_at_intent`]. Read-only, so a run asks it before its first herdr read and the
/// intent transaction asks it again.
pub(crate) fn intent_check(
    kind: CommandKind,
    view: &View<'_>,
    cmd: &Command,
    params: &Map<String, Value>,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
) -> IntentCheck {
    let caller = caller_of(cmd, view);
    match submit_check(kind, params, &caller, view, profile, composer, prepared) {
        Ok(facts) => decide_at_intent(kind, cmd, &facts, &caller, view, profile, prepared.now),
        Err(r) => IntentCheck::Refuse { reason: r.reason },
    }
}

/// The item's title as an agent may read it (`{item_title}`, the judge's input). The title of
/// an item a tracker made (`extra.intake_url`, `extra.linear_url`) was written by whoever can
/// write on the issue: an agent gets herd's own words in its place, naming the issue, and reads
/// the title in the item's note, quoted and marked as coming from outside. The title of an
/// item a pull request session made (`extra.pr_ref`) is the PR's: herd's words name the PR.
/// Any other item's title is the owner's or the planner's, as given. None: no title.
pub(crate) fn title_for_agents(row: &herd_store::model::Item) -> Option<String> {
    herd_profile::template::title_for_agents(&row.title, &row.key, &row.extra.to_value())
}

/// The context a contract and a first prompt are rendered for.
pub(crate) fn contract_ctx(
    view: &View<'_>,
    session: &str,
    harness: &str,
    role: Role,
    name: &str,
    plan: Option<&str>,
    item: Option<&str>,
) -> ContractCtx {
    let mut ctx = ContractCtx::new(session, harness, role, name);
    if let Some(p) = plan {
        ctx.plan = Some(p.to_string());
        if let Ok(Some(row)) = view.plan(p) {
            ctx.plan_title = Some(row.title.clone()).filter(|t| !t.is_empty());
            if let Some(ps) = row.planner_session_id {
                if let Ok(Some(planner)) = view.session(&ps) {
                    ctx.planner_name = planner.name;
                    ctx.planner_harness = Some(planner.harness);
                }
            }
        }
    }
    if let Some(i) = item {
        ctx.item = Some(i.to_string());
        if let Ok(Some(row)) = view.item(i) {
            ctx.item_key = Some(row.key.clone());
            ctx.item_title = title_for_agents(&row);
            ctx.done_rule = Some(row.done_rule.as_str().to_string());
            ctx.repo = row.repo.clone();
            ctx.note_path = row.note_path.clone();
            ctx.branch = row.branch.clone();
        }
    }
    ctx
}

/// The pure act check of wire.md section 8 for the kinds the executor runs.
pub fn submit_check(
    kind: CommandKind,
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    match kind {
        CommandKind::SessionStart => start_check(params, caller, view, profile, composer, prepared),
        CommandKind::SessionClose => close_check(params, caller, view, prepared),
        CommandKind::CloseDone => close_done_check(params, caller, view, prepared),
        CommandKind::WorktreeRemove => {
            crate::retire::check(params, caller, view, profile, prepared)
        }
        CommandKind::PaneFocus => focus_check(params, caller, view, prepared),
        k @ (CommandKind::PaneMove | CommandKind::PaneSwap | CommandKind::PaneResize) => {
            arrange_check(k, params, caller, prepared)
        }
        CommandKind::PaneReply => reply_check(params, caller, view, profile, composer, prepared),
        CommandKind::SessionWake => wake_check(params, caller, view, profile, composer, prepared),
        k @ (CommandKind::NudgeContinue
        | CommandKind::NudgeReport
        | CommandKind::NudgeCi
        | CommandKind::NudgeConflict
        | CommandKind::NudgeComments) => {
            nudge_check(k, params, caller, view, profile, composer, prepared)
        }
        CommandKind::SessionRestart => restart_check(params, caller, view, profile, prepared),
        CommandKind::PrSessionStart => {
            pr_session_check(params, caller, view, profile, composer, prepared)
        }
        CommandKind::RuleExec => crate::rule_exec::check(params, caller, profile),
        CommandKind::DispatchNext => {
            crate::dispatch::check(params, caller, view, profile, composer, prepared)
        }
        CommandKind::PrMerge => crate::merge::check(params, caller, view, profile, prepared),
        CommandKind::ReviewStart => {
            crate::review::check(params, caller, view, profile, composer, prepared)
        }
        other => Err(refuse(
            ErrorCode::Unsupported,
            "unsupported",
            format!("the executor does not run {other} in this build"),
            false,
        )),
    }
}

fn start_check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = SessionStart::from_map(params.clone()).map_err(|e| Refusal {
        code: e.code,
        reason: "invalid".into(),
        message: e.message,
        stored: false,
    })?;
    if !matches!(
        p.role,
        Role::Worker | Role::Planner | Role::Desk | Role::Routine
    ) {
        return Err(refuse(
            ErrorCode::Unsupported,
            "unsupported",
            format!("starting role {} is not in this build", p.role),
            false,
        ));
    }
    // wire.md section 8: a rule starts role routine only.
    if caller.actor == ActorKind::Rule && p.role != Role::Routine {
        return Err(not_allowed("a rule may start only role routine"));
    }
    // Resolve plan and item.
    let (plan, item) = match p.role {
        Role::Routine => {
            if p.plan.is_some() || p.item.is_some() || p.resume.is_some() {
                return Err(refuse(
                    ErrorCode::BadRequest,
                    "invalid",
                    "a routine has no plan, no item and no resume",
                    false,
                ));
            }
            routine_paths(&p, profile)?;
            (None, None)
        }
        Role::Desk => {
            if p.plan.is_some() || p.item.is_some() {
                return Err(refuse(
                    ErrorCode::BadRequest,
                    "invalid",
                    "a desk has no plan and no item",
                    false,
                ));
            }
            (None, None)
        }
        Role::Worker => {
            let Some(item_id) = p.item.clone() else {
                return Err(refuse(
                    ErrorCode::BadRequest,
                    "invalid",
                    "a worker needs an item",
                    false,
                ));
            };
            let row = view.item(&item_id).map_err(store_err)?.ok_or_else(|| {
                refuse(
                    ErrorCode::NotFound,
                    "not_found",
                    format!("no item {item_id}"),
                    false,
                )
            })?;
            (Some(row.plan_id.clone()), Some(row))
        }
        _ => {
            let Some(plan) = p.plan.clone() else {
                return Err(refuse(
                    ErrorCode::BadRequest,
                    "invalid",
                    "a planner needs a plan",
                    false,
                ));
            };
            if view.plan(&plan).map_err(store_err)?.is_none() {
                return Err(refuse(
                    ErrorCode::NotFound,
                    "not_found",
                    format!("no plan {plan}"),
                    false,
                ));
            }
            (Some(plan), None)
        }
    };
    // Who may submit (wire.md section 8): owner, local, herdd; a planner for its own plan.
    let plans_it = plan
        .as_deref()
        .map(|pl| plans(view, caller, pl))
        .transpose()?
        .unwrap_or(false);
    if !rights::may(CommandKind::SessionStart, &who(caller, false, plans_it)) {
        return Err(not_allowed(match caller.actor {
            ActorKind::Rule => "a rule may start only role routine",
            _ => "only a planner, for its own plan, may start sessions",
        }));
    }
    if prepared.readonly {
        return Err(refuse(
            ErrorCode::Unavailable,
            "herdr_readonly",
            "another herd instance acts on this herdr session",
            true,
        ));
    }
    let rc = role_cfg(profile, p.role);
    let harness = p.harness.clone().unwrap_or_else(|| rc.default.clone());
    // data.md section 5, "Resume uses the row that holds the id".
    let resumed = match &p.resume {
        Some(hs) => resume_row(
            view,
            prepared,
            &p,
            &harness,
            hs,
            plan.as_deref(),
            item.as_ref(),
        )?,
        None => None,
    };
    if let Some(i) = &item {
        // A resume continues the item's work where it was: the item's state and its worktree
        // are what that work left.
        if i.state != ItemState::Todo && p.resume.is_none() {
            return Err(refuse(
                ErrorCode::Precondition,
                "state",
                format!("item {} is {}, not todo", i.id, i.state),
                false,
            ));
        }
        let busy = view
            .sessions(&SessionFilter {
                item: Some(i.id.clone()),
                ..SessionFilter::default()
            })
            .map_err(store_err)?
            .into_iter()
            .any(|s| {
                s.role.as_deref() == Some("worker")
                    && matches!(s.state, SessionState::Starting | SessionState::Live)
            });
        if busy {
            return Err(refuse(
                ErrorCode::Precondition,
                "worker_exists",
                format!("item {} has a worker session", i.id),
                false,
            ));
        }
        let needs_repo = matches!(
            i.done_rule,
            herd_protocol::DoneRule::PrMerged | herd_protocol::DoneRule::CommitOnDefault
        );
        if needs_repo && i.repo.is_none() && p.repo.is_none() {
            return Err(refuse(
                ErrorCode::Precondition,
                "repo",
                format!("item {} needs a repository", i.id),
                false,
            ));
        }
        if prepared.worktree_exists == Some(true)
            && !p.force
            && p.resume.is_none()
            && !left_by_an_outage(view, &i.id).map_err(store_err)?
        {
            return Err(refuse(
                ErrorCode::Precondition,
                "worktree_exists",
                "wt already has a worktree for the item's branch",
                false,
            ));
        }
    }
    let h = harness_for(
        p.role,
        &harness,
        p.perm,
        p.model.clone(),
        caller,
        profile,
        composer,
        prepared,
    )?;
    let (manifest, perm, model, typing, tested) = (h.manifest, h.perm, h.model, h.typing, h.tested);
    if p.resume.is_some() && manifest.session.resume_args.is_empty() {
        return Err(refuse(
            ErrorCode::Precondition,
            "no_resume",
            format!("the {harness} manifest has no resume arguments"),
            false,
        ));
    }
    // A resume of a lost row starts that row again; any other start gets the id fixed at
    // submit.
    let session_id = match &resumed {
        Some(row) => row.id.clone(),
        None => prepared.session_id.clone().ok_or_else(|| {
            refuse(
                ErrorCode::Internal,
                "session_id",
                "no session id was fixed",
                false,
            )
        })?,
    };
    let item_id = item.as_ref().map(|i| i.id.clone());
    let key = item.as_ref().map(|i| i.key.as_str());
    let rule = routine_rule(&p, caller);
    let name = harness::agent_name(p.role, plan.as_deref(), key, rule.as_deref(), &|_| false);
    let ctx = contract_ctx(
        view,
        &session_id,
        &harness,
        p.role,
        &name,
        plan.as_deref(),
        item_id.as_deref(),
    );
    // harness.md section 3, "Resuming": no prompt is typed into a resumed conversation.
    let rendered = match (&p.resume, p.role, &p.prompt) {
        (Some(_), _, _) => None,
        (None, Role::Routine, Some(rel)) => Some(
            template::render_routine_prompt(&profile.templates, rel, &ctx).map_err(|e| {
                refuse(
                    ErrorCode::Precondition,
                    "render",
                    format!("the routine's prompt does not render: {e:?}"),
                    false,
                )
            })?,
        ),
        (None, _, _) => Some(
            template::render_first_prompt(
                &profile.templates,
                p.role,
                &ctx,
                &prepared.home.contract_file(&session_id),
            )
            .map_err(|e| {
                refuse(
                    ErrorCode::Precondition,
                    "render",
                    format!("the first prompt does not render: {e:?}"),
                    false,
                )
            })?,
        ),
    };
    Ok(ActFacts {
        session: Some(session_id),
        harness: Some(harness),
        perm: Some(perm),
        model,
        rendered,
        plan,
        item: item_id,
        repo: item.as_ref().and_then(|i| i.repo.clone()).or(p.repo),
        typing,
        typing_without_composer: typing && !tested,
        ..ActFacts::default()
    })
}

/// The agent name part of a routine (`r-{rule}`, harness.md section 3): the rule that starts
/// it, else the prompt file's name (the owner's own start of a routine).
pub(crate) fn routine_rule(p: &SessionStart, caller: &CheckCaller) -> Option<String> {
    if p.role != Role::Routine {
        return None;
    }
    caller.rule.clone().or_else(|| {
        p.prompt.as_deref().map(|rel| {
            Path::new(rel)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
    })
}

/// A routine names its prompt (a profile template under `prompts/`) and its start
/// directory, an absolute path under `repos_root`, `worktrees_root` or `worker_cwd`
/// (wire.md section 8: "under a `[paths]` root"; lexically here, resolved again at start).
fn routine_paths(p: &SessionStart, profile: &ActiveProfile) -> Result<(), Refusal> {
    let bad = |m: &str| refuse(ErrorCode::BadRequest, "invalid", m.to_string(), false);
    let Some(rel) = &p.prompt else {
        return Err(bad("a routine needs prompt, a template under prompts/"));
    };
    if !rel.starts_with("prompts/") || rel.contains("..") {
        return Err(bad("prompt must name a file under prompts/"));
    }
    let Some(cwd) = &p.cwd else {
        return Err(bad("a routine needs cwd, a folder under a [paths] root"));
    };
    let cwd = Path::new(cwd);
    let roots: Vec<String> = match &profile.profile {
        Some(pt) => vec![
            pt.paths.repos_root.clone(),
            pt.paths.worktrees_root.clone(),
            pt.paths.worker_cwd().to_string(),
        ],
        None => Vec::new(),
    };
    let under = cwd.is_absolute()
        && !cwd
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        && roots
            .iter()
            .filter(|r| !r.is_empty())
            .any(|r| cwd.starts_with(r));
    if !under {
        return Err(bad(
            "cwd must be an absolute folder under repos_root, worktrees_root or worker_cwd",
        ));
    }
    Ok(())
}

/// What a start in `role` with `harness` runs: the manifest, the permission mode, the model,
/// and whether the first prompt is typed with a tested composer. Refused when the profile does
/// not allow the harness or mode for the role (the owner on the web may choose another), or
/// the manifest does not list the role or offer the mode.
pub(crate) struct HarnessFacts {
    manifest: herd_profile::harness::Manifest,
    perm: PermMode,
    model: Option<String>,
    typing: bool,
    tested: bool,
}

#[allow(clippy::too_many_arguments)]
fn harness_for(
    role: Role,
    harness: &str,
    want_perm: Option<PermMode>,
    want_model: Option<String>,
    caller: &CheckCaller,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
) -> Result<HarnessFacts, Refusal> {
    let rc = role_cfg(profile, role);
    let p = HarnessReq {
        role,
        perm: want_perm,
        model: want_model,
    };
    let manifest = profile.manifests.get(harness).ok_or_else(|| {
        refuse(
            ErrorCode::BadRequest,
            "invalid",
            format!("no harness {harness}"),
            false,
        )
    })?;
    let allowed = rc.allow.get(harness).copied();
    if allowed.is_none() && !caller.owner_web {
        return Err(not_allowed(format!(
            "harness {harness} is not allowed for role {}",
            p.role
        )));
    }
    let perm = match (p.perm, allowed) {
        (Some(want), Some(max)) if want > max && !caller.owner_web => {
            return Err(not_allowed(format!(
                "permission mode {want} is above {max}, the most role {} allows for {harness}",
                p.role
            )));
        }
        (Some(want), _) => want,
        (None, Some(max)) => max,
        (None, None) => PermMode::Ask,
    };
    if !manifest.allows_role(p.role) {
        return Err(not_allowed(format!(
            "the {harness} manifest does not list role {}",
            p.role
        )));
    }
    if manifest.perm_argv(p.role, perm).is_none() {
        let offered = manifest.offered_modes(p.role);
        let offered = if offered.is_empty() {
            "none".to_string()
        } else {
            offered
                .iter()
                .map(|m| m.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        return Err(not_allowed(format!(
            "the {harness} manifest does not offer permission mode {perm} for role {}; it offers: {offered}",
            p.role
        )));
    }
    let model = p.model.clone().or_else(|| rc.models.get(harness).cloned());
    let version = prepared.versions.get(harness);
    let typing = manifest.launch.prompt == PromptMode::Type;
    let tested = version.is_some_and(|v| checks_version(manifest, composer, harness, v).is_some());
    Ok(HarnessFacts {
        manifest: manifest.clone(),
        perm,
        model,
        typing,
        tested,
    })
}

/// The part of a start request [`harness_for`] reads.
struct HarnessReq {
    role: Role,
    perm: Option<PermMode>,
    model: Option<String>,
}

/// `session.start` with `resume` (data.md section 5, harness.md section 3): which row the
/// harness session id `hs` belongs to, and whether it may run now. A `lost` row that holds it
/// is started again in place (returned), and must be of the same role, plan and item; a
/// `live` or `starting` holder is `precondition` (`in_use`); an `exited` holder gives the id
/// up at intent and a new row takes it, as does an id no row holds (None). Whatever the row,
/// herd never starts a second process on one transcript: an agent herdr lists now whose
/// `agent_session.value` is `hs` is `precondition` (`in_use`), and so is not knowing (herdr
/// did not list its agents). herdr's list is read only; that agent's pane is never acted on.
pub(crate) fn resume_row(
    view: &View<'_>,
    prepared: &Prepared,
    p: &SessionStart,
    harness: &str,
    hs: &str,
    plan: Option<&str>,
    item: Option<&herd_store::model::Item>,
) -> Result<Option<Session>, Refusal> {
    match &prepared.live_harness_sessions {
        None => {
            return Err(refuse(
                ErrorCode::Unavailable,
                "herdr_unavailable",
                format!(
                    "herdr did not list its agents, so herd cannot check that no agent runs \
                     harness session {hs}; try again when herdr answers"
                ),
                false,
            ))
        }
        Some(live) => {
            if let Some(pane) = live.get(hs) {
                return Err(refuse(
                    ErrorCode::Precondition,
                    "in_use",
                    format!(
                        "an agent in herdr pane {pane} runs harness session {hs}: two \
                         processes on one transcript corrupt it. Close that agent yourself, \
                         then resume"
                    ),
                    false,
                ));
            }
        }
    }
    let holder = view.session_by_harness_id(harness, hs).map_err(store_err)?;
    let Some(row) = holder else {
        return Ok(None);
    };
    match row.state {
        SessionState::Exited => Ok(None),
        SessionState::Live | SessionState::Starting => Err(refuse(
            ErrorCode::Precondition,
            "in_use",
            format!(
                "harness session {hs} belongs to session {}, which is {}",
                row.id, row.state
            ),
            false,
        )),
        SessionState::Lost => {
            let same = row.role.as_deref() == Some(p.role.as_str())
                && match p.role {
                    Role::Planner => row.plan_id.as_deref() == plan,
                    Role::Worker => row.item_id.as_deref() == item.map(|i| i.id.as_str()),
                    _ => row.plan_id.is_none() && row.item_id.is_none(),
                };
            if !same {
                return Err(refuse(
                    ErrorCode::Precondition,
                    "in_use",
                    format!(
                        "harness session {hs} belongs to session {} (role {}, plan {}, item \
                         {}), not to this {} start",
                        row.id,
                        row.role.as_deref().unwrap_or("none"),
                        row.plan_id.as_deref().unwrap_or("none"),
                        row.item_id.as_deref().unwrap_or("none"),
                        p.role
                    ),
                    false,
                ));
            }
            Ok(Some(row))
        }
    }
}

fn close_check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = SessionClose::from_map(params.clone()).map_err(|e| Refusal {
        code: e.code,
        reason: "invalid".into(),
        message: e.message,
        stored: false,
    })?;
    let s = match view.closable(&p.session, p.force) {
        Ok(s) => s,
        Err(herd_store::Error::Precondition { reason, message }) => {
            return Err(refuse(ErrorCode::Precondition, reason, message, false))
        }
        Err(e) => return Err(store_err(e)),
    };
    // I14: herd acts only on sessions it started (a role) or the owner adopted; never on
    // an unmanaged pane, whoever asks, the owner included, until an adopt flow exists.
    if s.role.is_none() {
        return Err(refuse(
            ErrorCode::Refused,
            "not_allowed",
            format!(
                "session {} is not managed by herd (no role); herd never closes a pane it did \
                 not start",
                s.id
            ),
            true,
        ));
    }
    // A live row re-bound to an agent herd did not start (a restore: herdr reuses pane ids
    // after a restart, and the agent may be the owner's) is not herd's to close either.
    if s.state == SessionState::Live && !view.bound_by_herd(&s.id).map_err(store_err)? {
        return Err(refuse(
            ErrorCode::Refused,
            "not_allowed",
            format!(
                "session {} is bound to an agent herd did not start (restored); herd never \
                 reads, types into or closes it",
                s.id
            ),
            true,
        ));
    }
    let plans_it = match s.plan_id.as_deref() {
        Some(pl) => plans(view, caller, pl)?,
        None => false,
    };
    if !rights::may(CommandKind::SessionClose, &who(caller, false, plans_it)) {
        return Err(not_allowed(match caller.actor {
            ActorKind::Rule => "a rule may not close sessions",
            _ => "only a planner, for sessions of its plan, may close sessions",
        }));
    }
    if prepared.readonly {
        return Err(refuse(
            ErrorCode::Unavailable,
            "herdr_readonly",
            "another herd instance acts on this herdr session",
            true,
        ));
    }
    Ok(ActFacts {
        session: Some(s.id.clone()),
        harness: Some(s.harness.clone()),
        perm: None,
        model: None,
        rendered: None,
        plan: s.plan_id.clone(),
        item: s.item_id.clone(),
        repo: None,
        typing: !p.force,
        typing_without_composer: false,
        ..ActFacts::default()
    })
}

/// `close.done`: herd's own close of a session that is safe to close ([`View::safe_to_close`]:
/// a resting worker or reviewer whose item is `done` or `closed`), as `session.close` closes
/// it without `force`. Only a session herd started and bound itself; anything else herd's
/// checks refuse as they refuse `session.close`.
fn close_done_check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = herd_protocol::kinds::CloseDone::from_map(params.clone()).map_err(invalid)?;
    may_send(CommandKind::CloseDone, caller)?;
    let s = own_live_row(view, CommandKind::CloseDone, &p.session)?;
    if !view.safe_to_close(&s).map_err(store_err)? {
        return Err(refuse(
            ErrorCode::Precondition,
            "not_done",
            format!(
                "session {} is not safe to close: it works, or its item is not done or closed",
                s.id
            ),
            false,
        ));
    }
    readonly(prepared)?;
    Ok(ActFacts {
        typing: true,
        ..facts_of(&s)
    })
}

pub(crate) fn invalid(e: herd_protocol::ErrorBody) -> Refusal {
    Refusal {
        code: e.code,
        reason: "invalid".into(),
        message: e.message,
        stored: false,
    }
}

fn readonly(prepared: &Prepared) -> Result<(), Refusal> {
    if prepared.readonly {
        return Err(refuse(
            ErrorCode::Unavailable,
            "herdr_readonly",
            "another herd instance acts on this herdr session",
            true,
        ));
    }
    Ok(())
}

/// The caller may send `kind` at all (wire.md section 8, through the one rights table).
fn may_send(kind: CommandKind, caller: &CheckCaller) -> Result<(), Refusal> {
    if rights::may(kind, &who(caller, false, false)) {
        Ok(())
    } else {
        Err(not_allowed(format!("this caller may not send {kind}")))
    }
}

/// The row an act on a pane names: herd started it (a role), it is `live`, and its binding
/// is one herd made for an agent it started ([`View::bound_by_herd`]: not restored, not
/// unmanaged). herd never reads, types into or closes anything else (I14), focuses it only
/// for the owner ([`focus_check`]), and moves, swaps or resizes it only for the owner on
/// the web ([`arrange_check`]).
fn own_live_row(view: &View<'_>, kind: CommandKind, sid: &str) -> Result<Session, Refusal> {
    let s = view.session(sid).map_err(store_err)?.ok_or_else(|| {
        refuse(
            ErrorCode::NotFound,
            "not_found",
            format!("no session {sid}"),
            false,
        )
    })?;
    if s.role.is_none() {
        return Err(refuse(
            ErrorCode::Refused,
            "not_allowed",
            format!(
                "session {sid} is not managed by herd (no role); herd never acts on a pane it \
                 did not start ({kind})"
            ),
            true,
        ));
    }
    if s.state != SessionState::Live || s.pane_id.is_none() || s.terminal_id.is_none() {
        return Err(refuse(
            ErrorCode::Precondition,
            "state",
            format!("session {sid} is {}, not live", s.state),
            false,
        ));
    }
    if !view.bound_by_herd(sid).map_err(store_err)? {
        return Err(refuse(
            ErrorCode::Refused,
            "not_allowed",
            format!(
                "session {sid} is bound to an agent herd did not start (restored); herd never \
                 reads, types into or closes it"
            ),
            true,
        ));
    }
    Ok(s)
}

/// The version whose composer checks herd types into `harness` at `running` with (T2): the
/// manifest's tested version, for itself or for a later one `[probe].newer` covers
/// ([`Manifest::checks_for`]), when herd-composer has a set for it. None: `no_composer`.
pub(crate) fn checks_version(
    manifest: &Manifest,
    composer: &dyn Composer,
    harness: &str,
    running: &str,
) -> Option<String> {
    manifest
        .checks_for(running)
        .filter(|t| composer.knows(harness, t))
        .map(str::to_string)
}

/// The version that typing into `row` checks (the start's, else the binary's),
/// and whether it has a tested composer set ([`checks_version`]).
pub(crate) fn composer_tested(
    row: &Session,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
) -> bool {
    let version = row
        .harness_version
        .clone()
        .or_else(|| prepared.versions.get(&row.harness).cloned());
    match (version, profile.manifests.get(&row.harness)) {
        (Some(v), Some(m)) => checks_version(m, composer, &row.harness, &v).is_some(),
        _ => false,
    }
}

fn facts_of(row: &Session) -> ActFacts {
    ActFacts {
        session: Some(row.id.clone()),
        harness: Some(row.harness.clone()),
        plan: row.plan_id.clone(),
        item: row.item_id.clone(),
        ..ActFacts::default()
    }
}

/// The owner may focus a pane herd did not start: the owner on the web or a `local`
/// caller. No session (planner, worker, reviewer, desk, routine, or a hook in one of them),
/// no rule and not herdd itself. herdd derives `local` for any process on the socket without
/// a herd pane context (wire.md section 5), the owner's own agents included.
pub(crate) fn owner_focus(caller: &CheckCaller) -> bool {
    matches!(caller.actor, ActorKind::Owner | ActorKind::Local)
}

/// `pane.focus` (owner, `local`). Two targets:
///
/// - The pane of a row herd started and bound, while that binding is current
///   ([`Prepared::binding_current`]: herdr settled, or the row bound in this herdr lifetime).
///   A row bound before a herdd restart is focusable as soon as herdr lists its terminal
///   again. The executor confirms the row's terminal and agent ([`gate::same_agent`]) right
///   before it asks herdr.
/// - A pane herd did not start, for the owner only ([`owner_focus`]): by `pane` (a herdr
///   pane id), or by `session` naming a row herd did not start or bind (unmanaged or
///   restored) that is live with a current binding ([`foreign_focus_check`]). The executor
///   asks herdr right before the focus that the pane is there now (and holds the row's
///   terminal); it never reads, types into, resizes, moves or closes that pane.
///
/// Anyone else naming a pane herd did not start is refused as before (`not_allowed`).
///
/// [`gate::same_agent`]: crate::gate::same_agent
pub(crate) fn focus_check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = PaneFocus::from_map(params.clone()).map_err(invalid)?;
    may_send(CommandKind::PaneFocus, caller)?;
    let sid = match (&p.session, &p.pane) {
        (Some(sid), _) => sid,
        (None, _) => {
            if !owner_focus(caller) {
                return Err(not_allowed(
                    "only the owner focuses a pane by its herdr pane id",
                ));
            }
            readonly(prepared)?;
            return Ok(ActFacts::default());
        }
    };
    if owner_focus(caller) && !view.bound_by_herd(sid).map_err(store_err)? {
        return foreign_focus_check(view, sid, prepared);
    }
    let row = own_live_row(view, CommandKind::PaneFocus, sid)?;
    if !prepared.binding_current(&row) {
        return Err(refuse(
            ErrorCode::Precondition,
            "lifetime",
            format!(
                "herdr is within its reconnect grace and herd bound session {} before this \
                 herdr connection, so it does not focus its pane yet",
                row.id
            ),
            false,
        ));
    }
    readonly(prepared)?;
    Ok(facts_of(&row))
}

/// The owner's `pane.focus` of a row herd did not start or bind (unmanaged, or restored to an
/// agent herd did not start): the row is `live` with a pane and a terminal, and its
/// binding is current, so its pane id is one of the herdr that answers.
fn foreign_focus_check(
    view: &View<'_>,
    sid: &str,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let s = view.session(sid).map_err(store_err)?.ok_or_else(|| {
        refuse(
            ErrorCode::NotFound,
            "not_found",
            format!("no session {sid}"),
            false,
        )
    })?;
    if s.state != SessionState::Live || s.pane_id.is_none() || s.terminal_id.is_none() {
        return Err(refuse(
            ErrorCode::Precondition,
            "state",
            format!("session {sid} is {}, not live", s.state),
            false,
        ));
    }
    if !prepared.binding_current(&s) {
        return Err(refuse(
            ErrorCode::Precondition,
            "lifetime",
            format!(
                "herdr is within its reconnect grace and session {sid} was bound before this \
                 herdr connection, so herd does not focus its pane yet"
            ),
            false,
        ));
    }
    readonly(prepared)?;
    Ok(facts_of(&s))
}

/// `pane.move`, `pane.swap`, `pane.resize`: the owner at the board arranges herdr's
/// panes, herd's own or not, so the act check needs no session row. The owner on the web
/// only: not a `local` caller (herdd derives `local` for any process without a herd pane
/// context, an agent herd started that drops its pane variables included), no session of any
/// role, no rule and not herdd. The executor asks herdr right before the call that every pane
/// the command names is there now; it never reads, types into, renames or closes a pane.
fn arrange_check(
    kind: CommandKind,
    params: &Map<String, Value>,
    caller: &CheckCaller,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = params.clone();
    match kind {
        CommandKind::PaneMove => PaneMove::from_map(p).map(drop),
        CommandKind::PaneSwap => PaneSwap::from_map(p).map(drop),
        _ => PaneResize::from_map(p).map(drop),
    }
    .map_err(invalid)?;
    may_send(kind, caller)?;
    if !caller.owner_web {
        return Err(not_allowed(format!(
            "only the owner in the web app sends {kind}"
        )));
    }
    readonly(prepared)?;
    Ok(ActFacts::default())
}

/// `pane.reply` (owner on web): the owner's own text, typed through the gate.
fn reply_check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = PaneReply::from_map(params.clone()).map_err(invalid)?;
    if !caller.owner_web {
        return Err(not_allowed(
            "only the owner in the web app replies into a pane",
        ));
    }
    let row = own_live_row(view, CommandKind::PaneReply, &p.session)?;
    readonly(prepared)?;
    if !composer_tested(&row, profile, composer, prepared) {
        return Err(refuse(
            ErrorCode::Refused,
            "no_composer",
            format!(
                "herd has no tested composer check for the {} version of session {}, so it \
                 types nothing into it",
                row.harness, row.id
            ),
            true,
        ));
    }
    // T5: Codex sends nothing for text that ends in a `$word` or `@word` token, while herdr
    // says it took it.
    let codex = profile
        .manifests
        .get(&row.harness)
        .is_some_and(|m| m.herdr_kind == "codex");
    if codex && template::ends_in_sigil_token(&p.text) {
        return Err(refuse(
            ErrorCode::Refused,
            "sigil_token",
            "Codex drops text that ends in a $word or @word token: end the reply with \
             something else",
            true,
        ));
    }
    Ok(ActFacts {
        rendered: Some(p.text.clone()),
        typing: true,
        ..facts_of(&row)
    })
}

/// `session.wake` (herdd; the owner too): the fixed pointer line, while the
/// session has news.
fn wake_check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = SessionWake::from_map(params.clone()).map_err(invalid)?;
    may_send(CommandKind::SessionWake, caller)?;
    let row = own_live_row(view, CommandKind::SessionWake, &p.session)?;
    readonly(prepared)?;
    if view.first_news(&row.id).map_err(store_err)?.is_none() {
        return Err(refuse(
            ErrorCode::Precondition,
            "already_read",
            format!("session {} has no unread news", row.id),
            false,
        ));
    }
    let pointer = profile
        .templates
        .get("nudges/pointer.txt")
        .map(|t| t.trim_end_matches('\n').to_string())
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| {
            refuse(
                ErrorCode::Precondition,
                "render",
                "the profile has no nudges/pointer.txt",
                false,
            )
        })?;
    Ok(ActFacts {
        rendered: Some(pointer),
        typing: true,
        typing_without_composer: !composer_tested(&row, profile, composer, prepared),
        ..facts_of(&row)
    })
}

/// The incident kinds a nudge answers (data.md section 6).
fn nudge_incidents(kind: CommandKind) -> &'static [IncidentKind] {
    match kind {
        CommandKind::NudgeReport => &[IncidentKind::ReportMissing],
        CommandKind::NudgeCi => &[IncidentKind::PrCiFailed],
        CommandKind::NudgeConflict => &[IncidentKind::PrConflict, IncidentKind::PrBehind],
        CommandKind::NudgeComments => &[IncidentKind::PrThreads, IncidentKind::PrChangesRequested],
        _ => &[IncidentKind::SessionIdleStuck],
    }
}

/// The forge fact of `repo#pr` says the repository is public (true) or private (false);
/// None when herd has not read it.
pub(crate) fn repo_public(view: &View<'_>, repo: &str, pr: i64) -> Option<bool> {
    let f = view
        .fact(herd_protocol::FactSource::Forge, &format!("pr:{repo}#{pr}"))
        .ok()
        .flatten()?;
    match f.snapshot.to_value()["visibility"].as_str() {
        Some("public") => Some(true),
        Some("private") => Some(false),
        _ => None,
    }
}

/// The PR an item records: its repository and the PR's number.
fn recorded_pr(item: &Item) -> Option<(String, i64)> {
    Some((item.repo.clone()?, item.pr_number?))
}

/// The facts `policy.show` decides on for a command of `kind` about `item`: the plan and
/// the item for every kind, and a repository only where the kind's own check gives the
/// command one. `session.start` takes its item's ([`start_check`]), and so does
/// `dispatch.next`, which is checked as the start of its item's worker. A forge nudge and
/// `pr.merge` take the one of the item's recorded PR, with what the forge says of it
/// ([`nudge_check`], [`crate::merge`]). No other kind carries one, so `[deny]` and the
/// public-repository cap are not guessed for it.
///
/// A `dispatch.next` is shown as one a watched merge led to, for an item herd has no answer
/// about (`bare` is false), as `policy.show` shows it without an item: what led to the item
/// is the dispatch check's to read, and each command's own trace says it.
pub(crate) fn shown_facts(kind: CommandKind, item: Item, view: &View<'_>) -> ActFacts {
    let pr = (herd_protocol::kinds::FORGE_NUDGES.contains(&kind)
        || matches!(kind, CommandKind::PrMerge | CommandKind::ReviewStart))
    .then(|| recorded_pr(&item))
    .flatten();
    let repo_public = pr.as_ref().and_then(|(r, n)| repo_public(view, r, *n));
    let repo = match kind {
        CommandKind::SessionStart | CommandKind::DispatchNext => item.repo,
        _ => pr.map(|(r, _)| r),
    };
    ActFacts {
        plan: Some(item.plan_id),
        item: Some(item.id),
        repo,
        repo_public,
        comments: kind == CommandKind::NudgeComments,
        ..ActFacts::default()
    }
}

/// `nudge.continue`, `nudge.report` for herd's own incidents and `nudge.ci`,
/// `nudge.conflict`, `nudge.comments` for the forge's (herdd, owner): a fixed template with
/// herd's own identifiers (`{item}`, `{pr}`); checked again at intent: the incident is still
/// open and about the session's item (and, for `nudge.continue`, the session). A forge nudge
/// needs an item with a PR; its repository goes through `[deny]` and, for `nudge.comments`,
/// the public-repository cap.
fn nudge_check(
    kind: CommandKind,
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = Nudge::from_map_of(kind, params.clone()).map_err(invalid)?;
    may_send(kind, caller)?;
    let row = own_live_row(view, kind, &p.session)?;
    readonly(prepared)?;
    let Some(item) = row.item_id.clone() else {
        return Err(refuse(
            ErrorCode::Precondition,
            "no_item",
            format!("session {} has no item to nudge about", row.id),
            false,
        ));
    };
    let forge = herd_protocol::kinds::FORGE_NUDGES.contains(&kind);
    let mut pr = None;
    if forge {
        let i = view.item(&item).map_err(store_err)?;
        match i.as_ref().and_then(recorded_pr) {
            Some(x) => pr = Some(x),
            None => {
                return Err(refuse(
                    ErrorCode::Precondition,
                    "no_pr",
                    format!("item {item} records no PR to nudge about"),
                    false,
                ))
            }
        }
    }
    match p.incident {
        Some(id) => {
            let inc = view.incident(id).map_err(store_err)?;
            let want = nudge_incidents(kind);
            let ok = inc.as_ref().is_some_and(|i| {
                i.closed_at.is_none()
                    && want.iter().any(|w| i.kind == w.as_str())
                    && i.item_id.as_deref() == Some(item.as_str())
                    && (kind != CommandKind::NudgeContinue
                        || i.session_id.as_deref() == Some(row.id.as_str()))
            });
            if !ok {
                let names: Vec<&str> = want.iter().map(|w| w.as_str()).collect();
                return Err(refuse(
                    ErrorCode::Precondition,
                    "incident",
                    format!(
                        "incident {id} is closed, or not a {} of session {} and item {item}",
                        names.join(" or "),
                        row.id
                    ),
                    false,
                ));
            }
        }
        None if caller.actor == ActorKind::Herdd => {
            return Err(refuse(
                ErrorCode::BadRequest,
                "invalid",
                format!("herdd files {kind} for an incident"),
                false,
            ));
        }
        None => {}
    }
    let rel = match kind {
        CommandKind::NudgeReport => "nudges/report.txt",
        CommandKind::NudgeCi => "nudges/ci.txt",
        CommandKind::NudgeConflict => "nudges/conflict.txt",
        CommandKind::NudgeComments => "nudges/comments.txt",
        _ => "nudges/continue.txt",
    };
    let text = profile.templates.get(rel).ok_or_else(|| {
        refuse(
            ErrorCode::Precondition,
            "render",
            format!("the profile has no {rel}"),
            false,
        )
    })?;
    let mut vars = std::collections::BTreeMap::new();
    vars.insert("item", item.clone());
    if let Some((repo, n)) = &pr {
        vars.insert("pr", format!("{repo}#{n}"));
    }
    let rendered = template::render(text, template::NUDGE_VARS, &vars)
        .map(|t| t.trim_end_matches('\n').to_string())
        .map_err(|e| {
            refuse(
                ErrorCode::Precondition,
                "render",
                format!("{rel} does not render: {e}"),
                false,
            )
        })?;
    Ok(ActFacts {
        rendered: Some(rendered),
        typing: true,
        typing_without_composer: !composer_tested(&row, profile, composer, prepared),
        repo: pr.as_ref().map(|(r, _)| r.clone()),
        repo_public: pr.as_ref().and_then(|(r, n)| repo_public(view, r, *n)),
        comments: kind == CommandKind::NudgeComments,
        ..facts_of(&row)
    })
}

/// The item key `pr_session.start` tracks a PR as (wire.md section 8): `<name>-<n>`, the
/// repository's name without its owner cut to fit the key pattern; when that key already
/// tracks another repository's PR, a 4-character hash of the owner is added.
pub(crate) fn adhoc_key(view: &View<'_>, repo: &str, pr: i64) -> Result<String, Refusal> {
    let (owner, name) = repo.split_once('/').unwrap_or(("", repo));
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let fit = |base: &str, suffix: &str| -> String {
        let room = 32usize.saturating_sub(suffix.len());
        let mut b: String = base.chars().take(room).collect();
        while b.ends_with(['-', '.', '_']) {
            b.pop();
        }
        if b.is_empty() || !b.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            b = format!("pr{b}").chars().take(room).collect();
        }
        format!("{b}{suffix}")
    };
    let plain = fit(&clean, &format!("-{pr}"));
    let tracks_other = |key: &str| -> Result<bool, Refusal> {
        Ok(view
            .item(&format!("adhoc/{key}"))
            .map_err(store_err)?
            .is_some_and(|i| !(i.repo.as_deref() == Some(repo) && i.pr_number == Some(pr))))
    };
    if !tracks_other(&plain)? {
        return Ok(plain);
    }
    // FNV-1a of the owner, 4 hex characters.
    let mut h: u32 = 0x811c9dc5;
    for b in owner.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    Ok(fit(&clean, &format!("-{:04x}-{pr}", h & 0xffff)))
}

/// `pr_session.start` (owner, `local`, a planner): a session on one of the PR's of
/// `[forge].owners` that is open as the forge last read it (herdd reads it first when its fact
/// is stale), in a worktree of the PR's branch. Task `review` starts a reviewer, the others a
/// worker. The PR is tracked by the item that records it, else by `adhoc/<name>-<n>`, made at
/// intent. The first prompt is the profile's `prompts/pr-<task>.md` (`reviewer.md` for
/// `review`), rendered now with [`template::WORKTREE_MARK`] for the worktree `wt` names later.
fn pr_session_check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = PrSessionStart::from_map(params.clone()).map_err(invalid)?;
    pr_session_facts(&p, caller, view, profile, composer, prepared, false)
}

/// The checks of [`pr_session_check`] on decoded params. `rested_free`: a session of the same
/// role on the item that rests doesn't hold the start back (`review.start`, a new head's
/// reviewer); otherwise every `starting` or `live` one does.
pub(crate) fn pr_session_facts(
    p: &PrSessionStart,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    composer: &dyn Composer,
    prepared: &Prepared,
    rested_free: bool,
) -> Result<ActFacts, Refusal> {
    // A planner may start one (of any plan: the PR is not in its plan); a worker, reviewer or
    // routine never (wire.md section 8, "Roles").
    let planner = caller.actor == ActorKind::Session && caller.role == Some(Role::Planner);
    if !rights::may(CommandKind::PrSessionStart, &who(caller, false, planner)) {
        return Err(not_allowed(
            "only the owner, a shell or a planner may start a PR session",
        ));
    }
    readonly(prepared)?;
    let Some(pt) = profile.profile.as_ref() else {
        return Err(refuse(
            ErrorCode::Precondition,
            "no_profile",
            "no acknowledged profile",
            false,
        ));
    };
    let (owner, _) = p.repo.split_once('/').unwrap_or_default();
    if !pt.forge.owners.iter().any(|o| o == owner) {
        return Err(refuse(
            ErrorCode::Refused,
            "invalid",
            format!("{owner} is not in forge.owners: herd reads and acts only there"),
            true,
        ));
    }
    let subject = format!("pr:{}#{}", p.repo, p.pr);
    let Some(fact) = view
        .fact(herd_protocol::FactSource::Forge, &subject)
        .map_err(store_err)?
    else {
        return Err(refuse(
            ErrorCode::Precondition,
            "facts_stale",
            format!("herd has not read {}#{} from the forge", p.repo, p.pr),
            false,
        ));
    };
    let snap = fact.snapshot.to_value();
    let state = snap["state"].as_str().unwrap_or("open");
    if state != "open" {
        return Err(refuse(
            ErrorCode::Precondition,
            "state",
            format!("{}#{} is {state}", p.repo, p.pr),
            false,
        ));
    }
    let branch = snap["branch"].as_str().unwrap_or_default().to_string();
    if herd_protocol::ids::branch(&branch).is_err() {
        return Err(refuse(
            ErrorCode::Refused,
            "invalid",
            format!("the PR's branch {branch:?} is not a branch herd works on"),
            true,
        ));
    }
    let role = p.role();
    // The item that tracks the PR, else the adhoc one this start makes.
    let open = tracking_item(view, &p.repo, p.pr).map_err(store_err)?;
    let (plan, item_id) = match open {
        Some(i) => (i.plan_id.clone(), i.id.clone()),
        None => {
            let key = adhoc_key(view, &p.repo, p.pr)?;
            let id = format!("adhoc/{key}");
            if let Some(i) = view.item(&id).map_err(store_err)? {
                return Err(refuse(
                    ErrorCode::Precondition,
                    "state",
                    format!(
                        "item {} that tracks this PR is {}: reopen it first",
                        i.id, i.state
                    ),
                    false,
                ));
            }
            ("adhoc".to_string(), id)
        }
    };
    let busy = view
        .sessions(&SessionFilter {
            item: Some(item_id.clone()),
            ..SessionFilter::default()
        })
        .map_err(store_err)?
        .into_iter()
        .any(|s| {
            s.role.as_deref() == Some(role.as_str())
                && (s.state == SessionState::Starting
                    || (s.state == SessionState::Live && !(rested_free && s.status.is_resting())))
        });
    if busy {
        return Err(refuse(
            ErrorCode::Precondition,
            "worker_exists",
            format!("item {item_id} has a live {role} session"),
            false,
        ));
    }
    let harness = pr_harness(view, profile, p);
    let h = harness_for(
        role,
        &harness,
        p.perm,
        p.model.clone(),
        caller,
        profile,
        composer,
        prepared,
    )?;
    let session_id = prepared.session_id.clone().ok_or_else(|| {
        refuse(
            ErrorCode::Internal,
            "session_id",
            "no session id was fixed",
            false,
        )
    })?;
    let key = item_id.split_once('/').map(|(_, k)| k.to_string());
    let name = harness::agent_name(role, Some(&plan), key.as_deref(), None, &|_| false);
    let mut ctx = ContractCtx::new(&session_id, &harness, role, &name);
    ctx.plan = Some(plan.clone());
    ctx.item = Some(item_id.clone());
    ctx.item_key = key;
    ctx.repo = Some(p.repo.clone());
    ctx.branch = Some(branch);
    ctx.pr = Some(format!("{}#{}", p.repo, p.pr));
    ctx.head_sha = Some(fact.head.clone()).filter(|h| !h.is_empty());
    ctx.worktree = Some(template::WORKTREE_MARK.to_string());
    let rendered = template::render_pr_prompt(
        &profile.templates,
        &p.task,
        &ctx,
        &prepared.home.contract_file(&session_id),
    )
    .map_err(|e| {
        refuse(
            ErrorCode::Precondition,
            "render",
            format!("the first prompt does not render: {e}"),
            false,
        )
    })?;
    Ok(ActFacts {
        session: Some(session_id),
        harness: Some(harness),
        perm: Some(h.perm),
        model: h.model,
        rendered: Some(rendered),
        plan: Some(plan),
        item: Some(item_id),
        repo: Some(p.repo.clone()),
        typing: h.typing,
        typing_without_composer: h.typing && !h.tested,
        repo_public: match snap["visibility"].as_str() {
            Some("public") => Some(true),
            Some("private") => Some(false),
            _ => None,
        },
        comments: p.task == "comments",
        bare: false,
        sha: None,
    })
}

/// The item that tracks a PR: one that records it and is neither done nor closed, a planned
/// item before an adhoc one, the oldest first. None when no such item is there.
fn tracking_item(view: &View<'_>, repo: &str, pr: i64) -> herd_store::Result<Option<Item>> {
    let mut items = view.items_by_pr(repo, pr)?;
    items.sort_by_key(|i| (i.plan_id == "adhoc", i.created_at));
    Ok(items
        .into_iter()
        .find(|i| !matches!(i.state, ItemState::Done | ItemState::Closed)))
}

/// The harness of a PR session: the one the request names; else, for a review,
/// the one `[roles.reviewer] by_worker` gives for the harness of the item's last worker;
/// else the role's `default` (profile.md section 2, `[roles.<role>]`). The act check, the
/// version probe before it and the start all ask this, so they agree.
pub(crate) fn pr_harness(view: &View<'_>, profile: &ActiveProfile, p: &PrSessionStart) -> String {
    if let Some(h) = &p.harness {
        return h.clone();
    }
    let rc = role_cfg(profile, p.role());
    if p.role() == Role::Reviewer && !rc.by_worker.is_empty() {
        let worker = tracking_item(view, &p.repo, p.pr)
            .ok()
            .flatten()
            .and_then(|i| worker_harness(view, &i.id));
        if let Some(h) = worker.and_then(|w| rc.by_worker.get(&w).cloned()) {
            return h;
        }
    }
    rc.default
}

/// The harness of the item's last worker session, whatever its state.
fn worker_harness(view: &View<'_>, item: &str) -> Option<String> {
    view.sessions(&SessionFilter {
        item: Some(item.to_string()),
        ..SessionFilter::default()
    })
    .ok()?
    .into_iter()
    .filter(|s| s.role.as_deref() == Some(Role::Worker.as_str()))
    .max_by_key(|s| s.created_at)
    .map(|s| s.harness)
}

/// `session.restart` (herdd, owner, `local`): a live and resting row herd bound (close,
/// then start on the same row), or a `lost` one (start only), with the harness's resume
/// arguments. A row bound to an agent herd did not start (restored) is never closed or typed
/// into: the owner closes that pane first, and then the row is `lost`.
fn restart_check(
    params: &Map<String, Value>,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    prepared: &Prepared,
) -> Result<ActFacts, Refusal> {
    let p = SessionRestart::from_map(params.clone()).map_err(invalid)?;
    may_send(CommandKind::SessionRestart, caller)?;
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
        return Err(refuse(
            ErrorCode::Refused,
            "not_allowed",
            format!("session {sid} is not managed by herd (no role); herd never restarts it"),
            true,
        ));
    }
    // A session herd holds itself because herdr restored it outside its flags is herd's to
    // restart: its pane is closed without typing (profile.md section 5, "Sandbox").
    let held_for_restart = view.held_for_restart(sid).map_err(store_err)?;
    match s.state {
        SessionState::Live => {
            if !held_for_restart && !view.bound_by_herd(sid).map_err(store_err)? {
                return Err(refuse(
                    ErrorCode::Precondition,
                    "in_use",
                    "Close the restored pane yourself, then restart.",
                    false,
                ));
            }
            if !s.status.is_resting() {
                return Err(refuse(
                    ErrorCode::Precondition,
                    "busy",
                    format!("session {sid} is {}: restart it when it rests", s.status),
                    false,
                ));
            }
        }
        SessionState::Lost => {}
        other => {
            return Err(refuse(
                ErrorCode::Precondition,
                "state",
                format!("session {sid} is {other}: only a live or lost session restarts"),
                false,
            ))
        }
    }
    if s.harness_session_id.is_none() {
        return Err(refuse(
            ErrorCode::Precondition,
            "no_harness_session",
            format!("session {sid} has no harness session id to resume"),
            false,
        ));
    }
    let resumable = profile
        .manifests
        .get(&s.harness)
        .is_some_and(|m| !m.session.resume_args.is_empty());
    if !resumable {
        return Err(refuse(
            ErrorCode::Precondition,
            "no_resume",
            format!("the {} manifest has no resume arguments", s.harness),
            false,
        ));
    }
    readonly(prepared)?;
    // A live session's restart types its exit line into the pane first, unless herd holds it
    // for this restart: then herd types nothing and closes the pane.
    Ok(ActFacts {
        typing: s.state == SessionState::Live && !held_for_restart,
        ..facts_of(&s)
    })
}

/// Commands of `kind` already counted for `session` (`[caps]`): done, running, or ended
/// `unknown` (maybe typed). A `session.wake` that ended `done` without reaching the agent
/// (merged into another, or its news read first) does not count; one a hook carried does.
/// Read through the session's index (`commands_by_session`), never every command row.
fn cap_used(view: &View<'_>, kind: CommandKind, session: &str) -> Option<u32> {
    let rows = view
        .commands(&CommandFilter::of_session(session, kind).statuses(&[
            CommandStatus::Done,
            CommandStatus::Running,
            CommandStatus::Unknown,
        ]))
        .ok()?;
    let n = rows
        .iter()
        .filter(|c| {
            kind != CommandKind::SessionWake
                || c.status != CommandStatus::Done
                || c.result
                    .as_ref()
                    .is_some_and(|r| herd_store::model::reached_agent(&r.to_value()))
        })
        .count();
    Some(n as u32)
}

/// A lane grant as `decide()` sees it; `None` for a row that names no lane or no light,
/// which then raises nothing.
fn switch_view(g: &herd_store::model::Grant) -> Option<SwitchView> {
    let (lane, light) = g.switch()?;
    Some(SwitchView {
        id: g.id.clone(),
        lane: lane.to_string(),
        light,
        kinds: g.kind_list(),
        level: g.level_value(),
    })
}

/// The pull request an item records, as its forge snapshot says (data.md section 6); `None`
/// when it records none or herd has no snapshot of it.
pub fn lane_pr(view: &View<'_>, item: &herd_store::model::Item) -> Option<LanePr> {
    let name = format!("{}#{}", item.repo.as_deref()?, item.pr_number?);
    let fact = view
        .fact(herd_protocol::FactSource::Forge, &format!("pr:{name}"))
        .ok()
        .flatten()?;
    Some(LanePr::from_snapshot(&name, &fact.snapshot.to_value()))
}

/// What the lanes read of an item: its row, the holds that force it Lit, and its pull
/// request as the forge last read it.
struct LaneParts {
    item: Item,
    holds: Vec<herd_protocol::types::Hold>,
    /// The holds could not be read: they count as there, so no switch reaches the item.
    holds_unread: bool,
    /// Lanes match its files and bound its labels. One that cannot be read is not known.
    pr: Option<LanePr>,
}

impl LaneParts {
    /// The item `id`; `None` when it cannot be read, so it is in no lane.
    fn read(view: &View<'_>, id: &str) -> Option<LaneParts> {
        let item = view.item(id).ok().flatten()?;
        let (holds, holds_unread) = match view.lit_holds(&item.id) {
            Ok(holds) => (holds.iter().map(|h| h.wire()).collect(), false),
            Err(_) => (Vec::new(), true),
        };
        let pr = lane_pr(view, &item);
        Some(LaneParts {
            item,
            holds,
            holds_unread,
            pr,
        })
    }

    fn lane_item(&self) -> LaneItem<'_> {
        LaneItem {
            plan: &self.item.plan_id,
            repo: self.item.repo.as_deref(),
            done_rule: self.item.done_rule,
            holds: &self.holds,
            holds_unread: self.holds_unread,
            pr: self.pr.as_ref(),
        }
    }
}

/// How many items of `lane` are `done`, each in the lane its repository, plan, kind and
/// pull request put it in now: what the audit of `[grades]` counts (profile.md section 3).
pub fn lane_done(view: &View<'_>, policy: &PolicyToml, lane: &str) -> herd_store::Result<u32> {
    let done = view.items(&herd_store::model::ItemFilter {
        states: vec![herd_protocol::ItemState::Done],
        ..Default::default()
    })?;
    let n = done
        .iter()
        .filter(|i| {
            let pr = lane_pr(view, i);
            let item = LaneItem {
                plan: &i.plan_id,
                repo: i.repo.as_deref(),
                done_rule: i.done_rule,
                holds: &[],
                holds_unread: false,
                pr: pr.as_ref(),
            };
            policy.lane_of(&item).is_some_and(|l| l.name == lane)
        })
        .count();
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// The lane and light of an item now, when its light is dim or dark (profile.md section 3,
/// "Lanes"): the same standing `decide()` raises a level from. `None` means Lit: herd knows
/// no lane, the item is in none, is forced Lit or outside its lane's band, or no switch is on.
pub fn lane_light(
    view: &View<'_>,
    profile: &ActiveProfile,
    item: &str,
    now: Ms,
) -> herd_store::Result<Option<(String, herd_protocol::Light)>> {
    let Some(policy) = profile
        .policy
        .as_ref()
        .filter(|p| profile.acked && !p.lane.is_empty())
    else {
        return Ok(None);
    };
    let Some(parts) = LaneParts::read(view, item) else {
        return Ok(None);
    };
    let switches: Vec<SwitchView> = view
        .live_grants(now)?
        .iter()
        .filter(|g| g.is_switch())
        .filter_map(switch_view)
        .collect();
    let st = policy::standing(policy, &parts.lane_item(), &switches);
    Ok(match (st.lane, st.switch) {
        (Some(lane), Some(w)) => Some((lane.name.clone(), w.light)),
        _ => None,
    })
}

/// The one builder of `decide()`'s input from store state (grants, pause, repository
/// visibility, `public_auto`). herdd never builds it.
pub fn decide_for(
    kind: CommandKind,
    facts: &ActFacts,
    caller: &CheckCaller,
    view: &View<'_>,
    profile: &ActiveProfile,
    now: Ms,
) -> Decision {
    let channel = if caller.owner_web {
        Channel::Web
    } else if matches!(caller.actor, ActorKind::Herdd | ActorKind::Supervisor) {
        Channel::Internal
    } else if caller.actor == ActorKind::Rule {
        Channel::Rule
    } else {
        Channel::Socket
    };
    // A switch (a grant that names a lane) reaches a command only through its item's lane:
    // it is never a plain grant, which would match every plan and repository.
    let (lane_grants, plain): (Vec<_>, Vec<_>) = view
        .live_grants(now)
        .unwrap_or_default()
        .into_iter()
        .partition(|g| g.is_switch());
    let grants: Vec<GrantView> = plain
        .into_iter()
        .map(|g| GrantView {
            kinds: g.kind_list(),
            level: g.level_value(),
            plan: g.plan_id,
            repo: g.repo,
        })
        .collect();
    let switches: Vec<SwitchView> = lane_grants.iter().filter_map(switch_view).collect();
    let policy = if profile.acked {
        profile.policy.as_ref()
    } else {
        None
    };
    // The command's item as the lanes see it, read only while the policy has a lane. An item
    // that cannot be read is in no lane.
    let parts = facts
        .item
        .as_deref()
        .filter(|_| policy.is_some_and(|p| !p.lane.is_empty()))
        .and_then(|id| LaneParts::read(view, id));
    let lane_item = parts.as_ref().map(LaneParts::lane_item);
    // Review backpressure: for a start of new work (a `todo` item's worker) while the policy
    // has `[backpressure]`, what waits for the owner. A queue that cannot be read counts as
    // at every threshold (fail closed).
    let new_work = matches!(kind, CommandKind::SessionStart | CommandKind::DispatchNext)
        && parts
            .as_ref()
            .is_some_and(|p| p.item.state == herd_protocol::ItemState::Todo);
    let waiting = (new_work && policy.is_some_and(|p| p.backpressure.is_some())).then(|| {
        view.waiting_for_owner()
            .map_or(policy::WAITING_UNREAD, |q| q.len() as u32)
    });
    // A lane's budget: for a start of new work in a lane with a `[budget]`, what the lane
    // spent today as herdd's ledger last counted it. A row from an earlier day is a new day,
    // nothing spent yet; no row or one that cannot be read counts as over (fail closed).
    let budgeted = match (new_work, policy, lane_item.as_ref()) {
        (true, Some(p), Some(item)) => p
            .lane_of(item)
            .filter(|l| p.budget.as_ref().is_some_and(|b| b.lane(&l.name).is_some())),
        _ => None,
    };
    let spent = budgeted.map(|lane| match view.lane_spend(&lane.name) {
        Ok(Some(row)) if now >= row.until => Spent::Usd(0),
        Ok(Some(row)) => Spent::Usd(u64::try_from(row.micros).unwrap_or(0)),
        Ok(None) => Spent::Unread("herd has not counted this lane's spend yet"),
        Err(_) => Spent::Unread("herd could not read this lane's spend"),
    });
    // The day's total: for a start of new work, in a lane or not, while `[budget]` has a
    // `total`, what herdd's ledger counted today across everything. The item is read here
    // when no lane did, since the total holds items in no lane too. As for a lane, a row from
    // an earlier day is nothing spent yet, and no row or one that cannot be read counts as
    // over (fail closed).
    let total_set = policy.is_some_and(|p| p.budget.as_ref().is_some_and(|b| b.total.is_some()));
    let start_kind = matches!(kind, CommandKind::SessionStart | CommandKind::DispatchNext);
    let todo = new_work
        || (total_set
            && start_kind
            && parts.is_none()
            && facts.item.as_deref().is_some_and(|id| {
                view.item(id)
                    .ok()
                    .flatten()
                    .is_some_and(|i| i.state == herd_protocol::ItemState::Todo)
            }));
    let spent_total =
        (total_set && todo).then(|| match view.lane_spend(herd_store::model::TOTAL_SPEND) {
            Ok(Some(row)) if now >= row.until => Spent::Usd(0),
            Ok(Some(row)) => Spent::Usd(u64::try_from(row.micros).unwrap_or(0)),
            Ok(None) => Spent::Unread("herd has not counted today's spend yet"),
            Err(_) => Spent::Unread("herd could not read today's spend"),
        });
    // `pr.merge`: whether a hard stop may be in play on the pull request it would merge.
    let hard_stop = match (kind, policy, facts.item.as_deref()) {
        (CommandKind::PrMerge, Some(p), Some(item)) => {
            crate::merge::hard_stop(view, item, &p.hard_stops.paths)
        }
        _ => None,
    };
    // `pr.merge`: whether the owner holds a session of the item (a `takeover` hold), with or
    // without a lane. Holds that cannot be read count as one (fail closed).
    let taken_over = match (kind, facts.item.as_deref()) {
        (CommandKind::PrMerge, Some(item)) => match view.lit_holds(item) {
            Ok(holds) => holds
                .into_iter()
                .find(|h| h.source == herd_protocol::HoldSource::Takeover.as_str())
                .map(|h| h.reason),
            Err(_) => Some("herd could not read the item's holds".to_string()),
        },
        _ => None,
    };
    // `pr.merge` herd files itself in a lane while `[grades]` sets an audit: how many of the
    // lane's items are done. One count that cannot be read is 0 (fail closed).
    let done_in_lane = match (kind, policy, lane_item.as_ref()) {
        (CommandKind::PrMerge, Some(p), Some(item)) if caller.actor == ActorKind::Herdd => p
            .grades
            .filter(|g| g.audit > 0)
            .and(p.lane_of(item))
            .map(|lane| lane_done(view, p, &lane.name).unwrap_or(0)),
        _ => None,
    };
    // The guard on the session the act names. One that cannot be read counts as held
    // (fail closed): herd types into no session it cannot tell is free.
    let guard = match facts.session.as_deref() {
        Some(s) => match view.guard(s) {
            Ok(g) => g.map(|g| g.mode),
            Err(_) => Some(GuardMode::Held),
        },
        None => None,
    };
    // herd's own hold of a session herdr restored outside its flags lets the restart through
    // (profile.md section 5, "Sandbox"). One that cannot be read is the owner's (fail closed).
    let restart_hold = facts
        .session
        .as_deref()
        .is_some_and(|s| view.held_for_restart(s).unwrap_or(false));
    let input = DecideInput {
        kind,
        caller: Caller {
            actor: caller.actor,
            channel,
            role: caller.role,
        },
        subject: Subject {
            plan: facts.plan.as_deref(),
            repo: facts.repo.as_deref(),
            repo_public: facts.repo_public,
            typing_without_composer: facts.typing_without_composer,
            comments: facts.comments,
            item: lane_item,
            switches: &switches,
            bare: facts.bare,
            guard,
            restart_hold,
            typing: facts.typing,
            waiting,
            hard_stop: hard_stop.as_deref(),
            taken_over: taken_over.as_deref(),
            spent,
            spent_total,
            done_in_lane,
        },
        policy,
        public_auto: profile
            .profile
            .as_ref()
            .is_some_and(|p| p.review.public_auto),
        grants: &grants,
        // An unreadable pause row counts as paused (fail closed, as data.md reads a missing
        // row); the store checks pause again at approve and at intent.
        paused: view.paused().unwrap_or(true),
        cap_used: match (&facts.session, kind) {
            (
                Some(s),
                CommandKind::NudgeContinue
                | CommandKind::NudgeReport
                | CommandKind::NudgeCi
                | CommandKind::NudgeConflict
                | CommandKind::NudgeComments
                | CommandKind::SessionWake
                | CommandKind::SessionRestart,
            ) => cap_used(view, kind, s),
            _ => None,
        },
    };
    let mut d = policy::decide(&input);
    // profile.md section 9: an act at `auto` relies on the acknowledged policy.toml. When
    // that acknowledgement does not point at the owner's web event with the same hash (a
    // process wrote state/acked/ itself), it is ignored for `auto`: the act waits for a
    // click. herdd raised the notice when it loaded the profile. A grant's `auto` is
    // clamped as well while that lasts (fail closed).
    if d.as_ == policy::DecidedAs::Approved
        && d.level == Some(herd_protocol::Level::Auto)
        && !caller.owner_web
        && profile.acked
        && !profile.policy_trusted
    {
        d.as_ = policy::DecidedAs::Suggested;
        d.level = Some(herd_protocol::Level::Click);
        if let Value::Array(t) = &mut d.trace {
            t.push(serde_json::json!({
                "layer": "ack_check",
                "trusted": false,
                "level": "click",
                "file": "policy.toml",
            }));
        }
    }
    d
}

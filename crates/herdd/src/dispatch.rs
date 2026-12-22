//! Actor derivation and the read methods; writes go to `submit`.

use std::sync::Arc;
use std::time::Duration;

use herd_profile::ack;
use herd_protocol::types::*;
use herd_protocol::{
    methods, ActorKind, BlockedKind, Channel, CommandKind, Ctx, Cursor, ErrorBody, ErrorCode,
    FactSource, IncidentKind, Request, Response, SessionStatus, Since,
};
use herd_store::model::{
    EventFilter, EventPage, EventQuery, IncidentSource, ItemFilter, Reader, SessionFilter,
    SessionPatch, Subject,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};

use crate::library;
use crate::state::{lock, Shared};
use crate::wire::{self, store_error, to_value, Caller};
use crate::{ack_edit, board_api, profile_edit, projection, settings, submit, HerdrView};

/// How a request arrived.
#[derive(Clone, Debug)]
pub(crate) enum Transport {
    Socket,
    /// Replayed from the spool, with its `spooled_at`.
    Spool(String),
    Web,
}

pub(crate) fn params<T: DeserializeOwned>(p: &Map<String, Value>) -> Result<T, ErrorBody> {
    serde_json::from_value(Value::Object(p.clone())).map_err(|e| {
        let msg = e.to_string();
        let mut err = ErrorBody::new(ErrorCode::BadRequest, format!("params: {msg}"));
        if let Some(k) = msg
            .split("field `")
            .nth(1)
            .and_then(|r| r.split('`').next())
        {
            err = err.detail("param", k);
        }
        err
    })
}

/// Derives the caller (wire.md section 5). Only sessions herd manages (a role) are
/// callers; an agent herd does not know is `local`. A call that sends the `HERD_RULE_RUN`
/// token of a `rule.exec` in flight gets that command as its cause.
pub(crate) async fn derive(shared: &Shared, ctx: Option<&Ctx>, channel: Channel) -> Caller {
    let mut c = derive_actor(shared, ctx, channel).await;
    c.cause = ctx
        .and_then(|x| x.rule_run.as_deref())
        .and_then(|t| shared.executor().and_then(|e| e.rule_run(t)));
    c
}

async fn derive_actor(shared: &Shared, ctx: Option<&Ctx>, channel: Channel) -> Caller {
    let local = Caller {
        actor: ActorKind::Local,
        channel,
        session: None,
        ctx_mismatch: false,
        rule: None,
        cause: None,
        pane: ctx.and_then(|c| c.pane.clone()),
    };
    let Some(ctx) = ctx else { return local };
    let ctx_session = ctx
        .session
        .clone()
        .filter(|s| herd_protocol::ids::session_id(s).is_ok());
    let Some(pane) = ctx.pane.clone() else {
        return local;
    };
    let p2 = pane.clone();
    let by_pane = shared
        .store
        .read(move |v| v.live_session_by_pane(&p2))
        .await
        .ok()
        .flatten()
        .filter(|s| s.role.is_some());
    if let Some(s) = by_pane {
        return match &ctx_session {
            Some(cs) if cs != &s.id => Caller {
                ctx_mismatch: true,
                rule: None,
                cause: None,
                ..local
            },
            _ => Caller {
                actor: ActorKind::Session,
                channel,
                session: Some(s),
                ctx_mismatch: false,
                rule: None,
                cause: None,
                pane: Some(pane),
            },
        };
    }
    if let Some(cs) = ctx_session {
        let row = shared
            .store
            .read(move |v| v.session(&cs))
            .await
            .ok()
            .flatten();
        if let Some(row) = row {
            let unbound = row.terminal_id.is_none()
                && row.role.is_some()
                && row.state != herd_protocol::SessionState::Exited;
            if unbound {
                if let Some(o) = shared.observer() {
                    if o.agent_in_pane(&pane, &row.harness) {
                        o.hint_rebind(&row.id, &pane);
                        return Caller {
                            actor: ActorKind::Session,
                            channel,
                            session: Some(row),
                            ctx_mismatch: false,
                            rule: None,
                            cause: None,
                            pane: Some(pane),
                        };
                    }
                }
            }
        }
    }
    local
}

/// Answers one request.
pub(crate) async fn handle(shared: &Arc<Shared>, req: Request, transport: Transport) -> Response {
    let id = req.id.clone();
    match handle_inner(shared, req, transport).await {
        Ok(result) => Response::Ok { id, result },
        Err(error) => Response::Err { id, error },
    }
}

async fn handle_inner(
    shared: &Arc<Shared>,
    req: Request,
    transport: Transport,
) -> Result<Value, ErrorBody> {
    if let Some(e) = req.version_error() {
        return Err(e);
    }
    let caller = match &transport {
        Transport::Web => Caller::owner(),
        Transport::Socket => derive(shared, req.ctx.as_ref(), Channel::Socket).await,
        Transport::Spool(_) => derive(shared, req.ctx.as_ref(), Channel::Spool).await,
    };
    let method = req.method.clone();
    let mut answer = answer(shared, req, transport, &caller).await;
    // A reviewer reads without the words others wrote about the work (agents.md, "An
    // independent review").
    if let (Ok(v), Some(me)) = (&mut answer, crate::review::blind(&caller)) {
        crate::review::redact(&method, me, v);
    }
    answer
}

async fn answer(
    shared: &Arc<Shared>,
    req: Request,
    transport: Transport,
    caller: &Caller,
) -> Result<Value, ErrorBody> {
    let caller = caller.clone();
    let spooled_at = match &transport {
        Transport::Spool(s) => Some(s.clone()),
        _ => None,
    };
    let p = &req.params;
    match req.method.as_str() {
        methods::HELLO => {
            let _: HelloParams = params(p)?;
            let mut h = hello(shared);
            h.paused = shared.store.read(|v| v.paused()).await.unwrap_or(false);
            Ok(to_value(&h))
        }
        methods::WHOAMI => whoami(shared, &caller),
        methods::BOARD_GET => {
            let _: BoardGetParams = params(p)?;
            board(shared).await
        }
        methods::ITEMS_LIST => items_list(shared, params(p)?).await,
        methods::ITEMS_GET => items_get(shared, params(p)?).await,
        methods::EVENTS_READ => events_read(shared, &caller, params(p)?).await,
        methods::EVENTS_ACK => events_ack(shared, &caller, params(p)?).await,
        methods::EVENTS_FOLLOW => Err(ErrorBody::new(
            ErrorCode::BadRequest,
            "events.follow is served on the socket; the web uses GET /api/events",
        )),
        methods::CMD_SUBMIT => submit::submit(shared, &caller, params(p)?, spooled_at).await,
        methods::CMD_APPROVE => submit::approve(shared, &caller, params(p)?).await,
        methods::CMD_DISMISS => submit::dismiss(shared, &caller, params(p)?).await,
        methods::CMD_GET => {
            let p: CmdIdParams = params(p)?;
            let cid = p.id.clone();
            match shared.store.read(move |v| v.command(&cid)).await {
                Ok(Some(c)) => {
                    // Why the command has its level: the trace decide() gave when the level
                    // was last stored (wire.md section 7). The lists leave it out.
                    let mut w = wire::command(&c);
                    w.trace = c.trace.as_ref().map(|t| t.to_value());
                    Ok(json!({ "command": w }))
                }
                Ok(None) => Err(ErrorBody::new(
                    ErrorCode::NotFound,
                    format!("no command {}", p.id),
                )
                .detail("command", p.id)),
                Err(e) => Err(store_error(e)),
            }
        }
        methods::POLICY_SHOW => policy_show(shared, params(p)?).await,
        methods::CONTRACT_GET => contract_get(shared, &caller, params(p)?).await,
        methods::SESSION_REPORT => session_report(shared, &caller, params(p)?).await,
        methods::SESSION_GATE => match transport {
            Transport::Socket => session_gate(shared, &caller, params(p)?).await,
            _ => Err(ErrorBody::new(
                ErrorCode::BadRequest,
                "session.gate is served on the socket only",
            )),
        },
        // The socket serves it on its own connection (socket.rs), since it may wait.
        methods::SESSION_DELIVER => Err(ErrorBody::new(
            ErrorCode::BadRequest,
            "session.deliver is served on the socket only",
        )),
        methods::WEB_OPEN => match transport {
            Transport::Socket => web_open(shared),
            _ => Err(ErrorBody::new(
                ErrorCode::BadRequest,
                "web.open is served on the socket only",
            )),
        },
        // Ends the owner's web sign-ins, which outlive a restart: the owner's shell
        // only, never an agent session.
        methods::WEB_SIGNOUT => match transport {
            Transport::Socket if caller.actor == ActorKind::Session => Err(ErrorBody::new(
                ErrorCode::OwnerRequired,
                "an agent session cannot end the owner's web sign-in",
            )),
            Transport::Socket => web_signout(shared),
            _ => Err(ErrorBody::new(
                ErrorCode::BadRequest,
                "web.signout is served on the socket only",
            )),
        },
        methods::SESSIONS_LIST => board_api::sessions_list(shared, params(p)?).await,
        methods::CMD_LIST => board_api::cmd_list(shared, params(p)?).await,
        methods::ACK_DIFF => board_api::ack_diff(shared, params(p)?).await,
        // herdr's layout names the owner's workspaces, tabs and panes, and a peek shows a
        // screen: the owner's web app only, never an agent on the socket.
        methods::LAYOUT_GET | methods::PANE_PEEK if !matches!(transport, Transport::Web) => {
            Err(ErrorBody::new(
                ErrorCode::BadRequest,
                format!("{} is served to the web app only", req.method),
            ))
        }
        methods::LAYOUT_GET => {
            let _: LayoutGetParams = params(p)?;
            board_api::layout_get(shared).await
        }
        methods::PANE_PEEK => board_api::pane_peek(shared, params(p)?).await,
        // The live view's keyboard types into the pane as the owner: the web app only.
        methods::TERM_CONTROL | methods::TERM_INPUT | methods::TERM_RELEASE
            if !matches!(transport, Transport::Web) =>
        {
            Err(ErrorBody::new(
                ErrorCode::BadRequest,
                format!("{} is served to the web app only", req.method),
            ))
        }
        methods::TERM_CONTROL => crate::term::control(shared, params(p)?).await,
        methods::TERM_INPUT => crate::term::input(shared, params(p)?).await,
        methods::TERM_RELEASE => crate::term::release(shared, params(p)?).await,
        // A profile file's live text is the owner's to edit: the web app only.
        methods::ACK_FILE if !matches!(transport, Transport::Web) => Err(ErrorBody::new(
            ErrorCode::BadRequest,
            format!("{} is served to the web app only", req.method),
        )),
        methods::ACK_FILE => ack_edit::ack_file(shared, params(p)?).await,
        methods::ACK_APPROVE_EDITED => ack_edit::approve_edited(shared, &caller, params(p)?).await,
        // The profile's files are the owner's: the board's own requests only. A session, a
        // shell, a rule or the supervisor edits nothing here (they write files the owner
        // approves, or ask).
        methods::PROFILE_READ | methods::PROFILE_WRITE | methods::PROFILE_SET
            if !(matches!(transport, Transport::Web) && caller.owner_web()) =>
        {
            Err(ErrorBody::new(
                ErrorCode::Refused,
                format!("{} is the owner's, on the board only", req.method),
            )
            .detail("reason", "not_allowed"))
        }
        methods::PROFILE_READ => profile_edit::read(shared, params(p)?).await,
        methods::PROFILE_WRITE => profile_edit::write(shared, params(p)?).await,
        methods::PROFILE_SET => profile_edit::set(shared, params(p)?).await,
        // What agents made, with the folders their sessions ran in: the owner's web app only.
        // Agents use the `artifacts` command.
        methods::LIBRARY_LIST => {
            let web = matches!(transport, Transport::Web);
            library::list(shared, web, params(p)?).await
        }
        methods::LIBRARY_GET => {
            let web = matches!(transport, Transport::Web);
            library::get(shared, web, params(p)?).await
        }
        methods::LIBRARY_COMMENT => {
            let web = matches!(transport, Transport::Web);
            crate::comments::comment(shared, web, params(p)?).await
        }
        // This machine's board settings: the web app's own, never an agent's.
        methods::SETTINGS_GET | methods::SETTINGS_SET if !matches!(transport, Transport::Web) => {
            Err(ErrorBody::new(
                ErrorCode::BadRequest,
                format!("{} is served to the web app only", req.method),
            ))
        }
        methods::SETTINGS_GET => {
            let _: SettingsGetParams = params(p)?;
            settings::get(shared).await
        }
        methods::SETTINGS_SET => settings::set(shared, &caller, params(p)?).await,
        methods::LAYOUT_TIDY => layout_tidy(shared, &caller, &transport, params(p)?).await,
        // When the owner and herd typed into each session and when it worked: the web app's
        // Floor only, never an agent's.
        methods::SESSIONS_TIMELINE if !matches!(transport, Transport::Web) => Err(ErrorBody::new(
            ErrorCode::BadRequest,
            format!("{} is served to the web app only", req.method),
        )),
        methods::SESSIONS_TIMELINE => board_api::sessions_timeline(shared, params(p)?).await,
        // The board in use: the owner is at this computer.
        methods::PRESENCE_HERE if !matches!(transport, Transport::Web) => Err(ErrorBody::new(
            ErrorCode::BadRequest,
            format!("{} is served to the web app only", req.method),
        )),
        methods::PRESENCE_HERE => {
            let _: PresenceHereParams = params(p)?;
            // The owner is back: the summary of a shift that ended, if one is due.
            crate::supervisor::owner_back(shared).await;
            Ok(json!({}))
        }
        // The rescues of removed worktrees, with their folders and repositories: the web app
        // only, never an agent's.
        methods::RESCUES_LIST if !matches!(transport, Transport::Web) => Err(ErrorBody::new(
            ErrorCode::BadRequest,
            format!("{} is served to the web app only", req.method),
        )),
        methods::RESCUES_LIST => {
            let _: Map<String, Value> = params(p)?;
            Ok(crate::rescues::answer(shared))
        }
        // The owner's PRs, with repositories, branches and people: the web app only.
        methods::PRS_LIST => {
            let _: Map<String, Value> = params(p)?;
            crate::prs::list(shared, matches!(transport, Transport::Web)).await
        }
        other => Err(
            ErrorBody::new(ErrorCode::UnknownMethod, format!("unknown method {other}"))
                .detail("method", other),
        ),
    }
}

/// `layout.tidy`: the owner on the web, or a `local` shell on the socket (a process herdd
/// does not derive as a herd session); never a session, and never from the spool. The
/// executor checks herdr and does the work (herd-exec `ExecHandle::tidy`).
async fn layout_tidy(
    shared: &Shared,
    caller: &Caller,
    transport: &Transport,
    p: LayoutTidyParams,
) -> Result<Value, ErrorBody> {
    let allowed = match transport {
        Transport::Web => caller.owner_web(),
        Transport::Socket => caller.actor == ActorKind::Local && !caller.ctx_mismatch,
        Transport::Spool(_) => false,
    };
    if !allowed {
        return Err(ErrorBody::new(
            ErrorCode::Refused,
            "herd layout tidy is the owner's: run it from a shell of your own, not from a herd \
             session",
        )
        .detail("reason", "not_allowed"));
    }
    let Some(exec) = shared.executor().cloned() else {
        return Err(ErrorBody::new(
            ErrorCode::Unavailable,
            "the executor is not running",
        ));
    };
    exec.tidy(p.apply).await.map_err(|r| r.to_error())
}

pub(crate) fn herdr_text(v: HerdrView) -> &'static str {
    match v {
        HerdrView::Off => "off",
        HerdrView::Unreachable => "unreachable",
        HerdrView::Connected { readonly: false } => "connected",
        HerdrView::Connected { readonly: true } => "readonly",
    }
}

pub(crate) fn hello(shared: &Shared) -> HelloResult {
    let mut caps: Vec<String> = ["events.follow", "http", "sse"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    match shared.herdr_view() {
        HerdrView::Connected { readonly: false } => caps.push("herdr".into()),
        HerdrView::Connected { readonly: true } => caps.push("herdr.readonly".into()),
        _ => {}
    }
    if let Some(c) = crate::forge::capability(shared) {
        caps.push(c.into());
    }
    for m in shared.profile().manifests.iter() {
        caps.push(format!("harness.{}", m.id));
    }
    let ident = shared.store.identity();
    HelloResult {
        protocol: "herd".into(),
        api: herd_protocol::API,
        rev: herd_protocol::REV,
        daemon: env!("CARGO_PKG_VERSION").into(),
        profile: ident.profile.clone(),
        machine: ident.machine_id.clone(),
        epoch: ident.epoch.clone(),
        head: shared.store.head().to_string(),
        paused: false, // read from the store by the caller
        capabilities: caps,
    }
}

fn whoami(shared: &Shared, caller: &Caller) -> Result<Value, ErrorBody> {
    let s = if caller.actor == ActorKind::Session {
        caller.session.as_ref()
    } else {
        None
    };
    Ok(to_value(&WhoamiResult {
        actor: caller.wire_actor(),
        session: s.map(wire::session),
        role: s.and_then(|s| s.role.clone()),
        item: s.and_then(|s| s.item_id.clone()),
        plan: s.and_then(|s| s.plan_id.clone()),
        home: shared.home.root().to_string_lossy().into_owned(),
        profile: shared.store.identity().profile.clone(),
    }))
}

async fn board(shared: &Shared) -> Result<Value, ErrorBody> {
    let herdr = shared.herdr_view();
    let web_session = !lock(&shared.web).sessions.is_empty();
    let forge = crate::forge::text(shared);
    let now = shared.now();
    let profile = shared.profile();
    let day = crate::supervisor::day_start(shared, now);
    let r = shared
        .store
        .read(move |v| {
            let owner = v.consumer("inbox")?.map(|c| c.seq);
            let mut b = projection::board(v, owner, &herdr, web_session, forge)?;
            b.away_until = away_until(v, now)?;
            b.supervisor = crate::supervisor::board_field(v, &profile, day, now)?;
            b.backpressure = crate::lanes::backpressure(&profile, v)?;
            crate::cards::decorate(v, &mut b, now)?;
            b.costs = crate::ledger::board_field(v, &profile, day, now)?;
            Ok::<_, herd_store::Error>(b)
        })
        .await
        .map_err(store_error)?;
    Ok(to_value(&r))
}

async fn items_list(shared: &Shared, p: ItemsListParams) -> Result<Value, ErrorBody> {
    let mut states = Vec::new();
    for s in &p.state {
        states.push(herd_protocol::ItemState::parse(s).map_err(ErrorBody::from)?);
    }
    let (profile, now) = (shared.profile(), shared.now());
    let r = shared
        .store
        .read(move |v| {
            let items = v.items(&ItemFilter {
                plan: p.plan.clone(),
                states,
            })?;
            let lanes = crate::lanes::Lanes::read(&profile, v, now)?;
            let mut out = Vec::new();
            for i in items {
                let deps = v.deps(&i.id)?.into_iter().map(|d| d.depends_on).collect();
                let startable = v.startable(&i.plan_id)?.contains(&i.id);
                if p.startable && !startable {
                    continue;
                }
                let session = worker_of(v, &i.id)?;
                let mut w = wire::item(&i, deps, startable, session);
                w.lane = lanes.of(&i);
                w.head_sha = v.item_head(&i)?;
                out.push(w);
            }
            Ok::<_, herd_store::Error>(ItemsListResult { items: out })
        })
        .await
        .map_err(store_error)?;
    Ok(to_value(&r))
}

fn worker_of(v: &herd_store::View<'_>, item: &str) -> herd_store::Result<Option<String>> {
    Ok(v.sessions(&SessionFilter {
        item: Some(item.to_string()),
        states: vec![
            herd_protocol::SessionState::Starting,
            herd_protocol::SessionState::Live,
        ],
        ..SessionFilter::default()
    })?
    .into_iter()
    .find(|s| s.role.as_deref() == Some("worker"))
    .map(|s| s.id))
}

async fn items_get(shared: &Shared, p: ItemsGetParams) -> Result<Value, ErrorBody> {
    let Some(item) = p.item.clone() else {
        return Err(ErrorBody::bad_param("item", "give item"));
    };
    let i2 = item.clone();
    let want_threads = p.threads;
    let (profile, now) = (shared.profile(), shared.now());
    let r = shared
        .store
        .read(move |v| {
            let Some(i) = v.item(&i2)? else {
                return Ok(None);
            };
            let lanes = crate::lanes::Lanes::read(&profile, v, now)?;
            // cli.md `herd item threads`: the counted ids come from the item's PR fact only.
            let threads = if want_threads {
                Some(counted_threads(v, &i)?)
            } else {
                None
            };
            let deps = v.deps(&i.id)?.into_iter().map(|d| d.depends_on).collect();
            let startable = v.startable(&i.plan_id)?.contains(&i.id);
            let session = worker_of(v, &i.id)?;
            let reports = v
                .reports(&i.id)?
                .iter()
                .map(|r| json!({"id": r.id, "body": r.body, "session": r.session_id}))
                .collect();
            let sessions = v
                .sessions(&SessionFilter {
                    item: Some(i.id.clone()),
                    ..SessionFilter::default()
                })?
                .iter()
                .map(|s| to_value(&wire::session(s)))
                .collect();
            let incidents = v
                .incidents_of(Some(&i.id), None)?
                .iter()
                .map(|x| json!({"id": x.id, "kind": x.kind, "subject": x.subject, "open": x.closed_at.is_none()}))
                .collect();
            let commands = v
                .commands(&herd_store::model::CommandFilter {
                    item: Some(i.id.clone()),
                    ..Default::default()
                })?
                .iter()
                .map(|c| to_value(&wire::command(c)))
                .collect();
            Ok::<_, herd_store::Error>(Some((
                ItemsGetResult {
                    item: {
                        let mut w = wire::item(&i, deps, startable, session);
                        w.lane = lanes.of(&i);
                        w.head_sha = v.item_head(&i)?;
                        w
                    },
                    reports,
                    sessions,
                    incidents,
                    commands,
                    threads: threads.clone().flatten(),
                    thread_list: if want_threads {
                        thread_list(v, &i)?
                    } else {
                        None
                    },
                },
                threads,
            )))
        })
        .await
        .map_err(store_error)?;
    match r {
        // Asked for threads and no PR fact holds them: herd cannot tell which count.
        Some((_, Some(None))) => Err(ErrorBody::new(
            ErrorCode::Unsupported,
            "herd has not read this item's PR from the forge (no PR recorded, or no forge), \
             so it cannot say which review threads count. Ask the owner with herd ask.",
        )
        .detail("needs", "forge")
        .detail("item", item)
        .next("herd ask -m \"…\"")),
        Some((r, _)) => Ok(to_value(&r)),
        None => {
            Err(ErrorBody::new(ErrorCode::NotFound, format!("no item {item}")).detail("item", item))
        }
    }
}

/// The counted review thread ids of an item's PR fact (data.md section 6,
/// `threads.counted`); `None` when the item has no PR fact, or the fact has no thread list.
fn counted_threads(
    v: &herd_store::View<'_>,
    i: &herd_store::model::Item,
) -> herd_store::Result<Option<Vec<String>>> {
    let (Some(repo), Some(pr)) = (&i.repo, i.pr_number) else {
        return Ok(None);
    };
    let Some(fact) = v.fact(FactSource::Forge, &format!("pr:{repo}#{pr}"))? else {
        return Ok(None);
    };
    let snap = fact.snapshot.to_value();
    Ok(snap
        .pointer("/threads/counted")
        .and_then(Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        }))
}

/// Each counted thread's id, file, line and URL from the item's PR fact (`threads.list`).
fn thread_list(
    v: &herd_store::View<'_>,
    i: &herd_store::model::Item,
) -> herd_store::Result<Option<Vec<Value>>> {
    let (Some(repo), Some(pr)) = (&i.repo, i.pr_number) else {
        return Ok(None);
    };
    Ok(v.fact(FactSource::Forge, &format!("pr:{repo}#{pr}"))?
        .and_then(|f| f.snapshot.to_value()["threads"]["list"].as_array().cloned()))
}

/// The reader of an `inbox` read: the session, or the owner on web; a local caller has no
/// inbox.
pub(crate) fn reader_of(caller: &Caller) -> Option<Reader> {
    if caller.owner_web() {
        return Some(Reader::Owner);
    }
    caller.session_id().map(|s| Reader::Session(s.to_string()))
}

/// The consumer a read without `since` or `consumer` uses: the session's own, the owner's
/// `inbox`, else `local:default`.
fn default_consumer(caller: &Caller) -> String {
    if caller.owner_web() {
        return "inbox".into();
    }
    match caller.session_id() {
        Some(s) => s.to_string(),
        None => "local:default".into(),
    }
}

/// The cursor-move rule (wire.md section 6).
fn may_move(caller: &Caller, consumer: &str) -> bool {
    caller.session_id() == Some(consumer)
        || (consumer == "inbox" && caller.owner_web())
        || (consumer.starts_with("local:") && caller.actor == ActorKind::Local)
}

fn refused_move(consumer: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::Refused,
        format!("this caller may not move consumer {consumer}"),
    )
    .detail("reason", "not_allowed")
}

pub(crate) fn wire_page(shared: &Shared, page: &EventPage) -> EventsReadResult {
    let epoch = shared.store.identity().epoch.clone();
    let profile = shared.store.identity().profile.clone();
    EventsReadResult {
        events: page
            .events
            .iter()
            .map(|e| wire::event(e, &epoch, &profile))
            .collect(),
        next: page.next.to_string(),
        head: page.head.to_string(),
        more: page.more,
    }
}

async fn events_read(
    shared: &Shared,
    caller: &Caller,
    p: EventsReadParams,
) -> Result<Value, ErrorBody> {
    let limit = match p.limit {
        None => EventQuery::DEFAULT_LIMIT,
        Some(n) if (1..=EventQuery::MAX_LIMIT).contains(&n) => n,
        Some(_) => {
            return Err(ErrorBody::bad_param(
                "limit",
                format!("limit is 1 to {}", EventQuery::MAX_LIMIT),
            ))
        }
    };
    // A reviewer reads its inbox only (agents.md, "An independent review").
    let mut p = p;
    p.inbox |= crate::review::blind(caller).is_some();
    // wire.md section 6: an inbox holds only the caller's news; a `local` caller has none.
    // A wait still waits its whole time (live smoke, second run: answering at once made a
    // shell loop around `herd events --wait` spin).
    if p.inbox && reader_of(caller).is_none() {
        if let Some(ms) = p.wait_ms.filter(|ms| *ms > 0) {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        return Ok(to_value(&EventsReadResult {
            events: Vec::new(),
            next: shared.store.head().to_string(),
            head: shared.store.head().to_string(),
            more: false,
        }));
    }
    let has_filters =
        !p.kinds.is_empty() || p.plan.is_some() || p.item.is_some() || p.session.is_some();
    let filter = EventFilter {
        kinds: p.kinds.clone(),
        plan: p.plan.clone(),
        item: p.item.clone(),
        session: p.session.clone(),
        inbox: if p.inbox { reader_of(caller) } else { None },
    };
    let (mut since, consumer) = match (&p.since, &p.consumer) {
        (Some(_), Some(_)) => {
            return Err(ErrorBody::bad_param(
                "since",
                "give since or consumer, not both",
            ))
        }
        (Some(s), None) => (Some(s.parse::<Since>().map_err(ErrorBody::from)?), None),
        (None, Some(c)) => (None, Some(c.clone())),
        (None, None) => (None, Some(default_consumer(caller))),
    };
    if p.ack {
        match &consumer {
            Some(c) if may_move(caller, c) => {}
            Some(c) => return Err(refused_move(c)),
            None => {}
        }
    }
    let move_ = p.ack && !has_filters;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(p.wait_ms.unwrap_or(0));
    loop {
        let page = match &consumer {
            Some(c) => shared
                .store
                .consumer_events(c.clone(), filter.clone(), limit, move_)
                .await
                .map_err(store_error)?,
            None => {
                let q = EventQuery {
                    since: since.clone().unwrap_or(Since::Zero),
                    limit,
                    filter: filter.clone(),
                };
                shared.store.events(q).await.map_err(store_error)?
            }
        };
        let now = tokio::time::Instant::now();
        if !page.events.is_empty() || now >= deadline || page.more {
            return Ok(to_value(&wire_page(shared, &page)));
        }
        if consumer.is_none() {
            since = Some(Since::Cursor(page.next.clone()));
        }
        let wait = shared.store.wait_for_events(&page.next);
        match tokio::time::timeout(deadline - now, wait).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return Err(store_error(e)),
            Err(_) => {
                // One last read so `next` covers what passed meanwhile.
                continue;
            }
        }
    }
}

async fn events_ack(
    shared: &Shared,
    caller: &Caller,
    p: EventsAckParams,
) -> Result<Value, ErrorBody> {
    if !may_move(caller, &p.consumer) {
        return Err(refused_move(&p.consumer));
    }
    let cursor: Cursor = p.cursor.parse().map_err(ErrorBody::from)?;
    let ident = shared.store.identity().clone();
    if cursor.epoch != ident.epoch || cursor.seq > shared.store.head().seq {
        let reason = if cursor.epoch != ident.epoch {
            herd_store::GapReason::EpochChanged
        } else {
            herd_store::GapReason::Ahead
        };
        let oldest = shared
            .store
            .read(|v| v.oldest())
            .await
            .map_err(store_error)?;
        return Err(store_error(herd_store::Error::Gap(herd_store::Gap {
            reason,
            oldest,
            head: shared.store.head(),
        })));
    }
    shared
        .store
        .save_cursor(p.consumer.clone(), cursor.clone())
        .await
        .map_err(store_error)?;
    Ok(to_value(&EventsAckResult {
        consumer: p.consumer,
        cursor: cursor.to_string(),
    }))
}

/// The start point and filter of a follow (socket) or SSE stream.
pub(crate) fn follow_filter(
    caller: &Caller,
    kinds: Vec<String>,
    plan: Option<String>,
    item: Option<String>,
    session: Option<String>,
    inbox: bool,
) -> EventFilter {
    // A reviewer follows its inbox only (agents.md, "An independent review").
    let inbox = inbox || crate::review::blind(caller).is_some();
    EventFilter {
        kinds,
        plan,
        item,
        session,
        inbox: if inbox { reader_of(caller) } else { None },
    }
}

/// Where a stream starts: `since` (default `head`) or a consumer's cursor.
pub(crate) async fn stream_start(
    shared: &Shared,
    since: Option<&str>,
    consumer: Option<&str>,
) -> Result<Cursor, ErrorBody> {
    if let Some(c) = consumer {
        let name = c.to_string();
        let stored = shared
            .store
            .read(move |v| v.consumer(&name))
            .await
            .map_err(store_error)?;
        return Ok(match stored {
            Some(s) => Cursor::new(s.epoch, s.seq),
            None => shared.store.head(),
        });
    }
    match since
        .map(|s| s.parse::<Since>())
        .transpose()
        .map_err(ErrorBody::from)?
    {
        None | Some(Since::Head) => Ok(shared.store.head()),
        Some(Since::Zero) => Ok(Cursor::new(shared.store.identity().epoch.clone(), 0)),
        Some(Since::Cursor(c)) => {
            // Validate now so a gap is the first answer.
            let q = EventQuery::after(c.clone()).limit(1);
            shared.store.events(q).await.map_err(store_error)?;
            Ok(c)
        }
    }
}

/// `policy.show`: every level and trace from `decide()` itself (through the executor's one
/// input builder, for a neutral `local` caller, and a planner for `session.start`), so
/// the shown level is the enforced one:
/// compiled default, the acknowledged `policy.toml`, grants, the compiled maximum, pause.
async fn policy_show(shared: &Shared, p: PolicyShowParams) -> Result<Value, ErrorBody> {
    let Some(exec) = shared.executor().cloned() else {
        return Err(ErrorBody::new(ErrorCode::Unavailable, "no executor").detail("what", "herdd"));
    };
    let mut levels = std::collections::BTreeMap::new();
    for k in CommandKind::ALL {
        if herd_profile::policy::compiled_default(*k).is_none() {
            continue;
        }
        if let Some(l) = exec.level(*k).await.level {
            levels.insert(k.as_str().to_string(), l.as_str().to_string());
        }
    }
    let now = shared.now();
    let lane_profile = shared.profile();
    let zone = shared.zone.clone();
    let (paused, grants, pause_reason, lanes) = shared
        .store
        .read(move |v| {
            let g: Vec<Value> = v
                .live_grants(now)?
                .iter()
                .map(|g| {
                    let mut row = json!({"id": g.id, "origin": g.origin, "kinds": g.kinds.to_value(), "level": g.level, "plan": g.plan_id, "repo": g.repo,
                                "created_at": herd_protocol::format_ms(g.created_at), "expires_at": herd_protocol::format_ms(g.expires_at)});
                    // A switch also says which lane it switches, and to which light.
                    if let (Some((lane, light)), Some(m)) = (g.switch(), row.as_object_mut()) {
                        m.insert("lane".into(), json!(lane));
                        m.insert("light".into(), json!(light.as_str()));
                    }
                    row
                })
                .collect();
            let mut lanes = crate::lanes::Lanes::read(&lane_profile, v, now)?.list();
            crate::grades::annotate(&lane_profile, v, now, &mut lanes)?;
            crate::openings::annotate(&zone, &lane_profile, v, now, &mut lanes)?;
            let paused = v.paused()?;
            // The pause row's cause is the `policy.tightened` event that carries the reason.
            let reason = match (paused, v.policy("pause")?) {
                (true, Some(row)) => v
                    .event_at(row.cause_seq)?
                    .and_then(|e| pause_reason_of(&e.payload.to_value())),
                _ => None,
            };
            Ok::<_, herd_store::Error>((paused, g, reason, lanes))
        })
        .await
        .map_err(store_error)?;
    let profile = shared.profile();
    let until = shared
        .store
        .read(move |v| away_until(v, now))
        .await
        .map_err(store_error)?;
    let away = profile.policy.as_ref().filter(|_| profile.acked).map(|p| {
        json!({
            "kinds": p.away.kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
            "new_work": p.away.new_work.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
            "max_hours": p.away.max_hours,
            "until": until,
        })
    });
    // The presets while there are lanes: what each gives every lane, so the board and the
    // CLI send a preset's lights as herd has them, and how long each lasts when it says.
    let with_lanes = profile
        .policy
        .as_ref()
        .filter(|p| profile.acked && !p.lane.is_empty());
    let presets = with_lanes.map(|p| {
        let names = std::iter::once(herd_protocol::PRESET_TODAY)
            .chain(p.presets.0.keys().map(String::as_str));
        let mut m = Map::new();
        for name in names {
            if let Some(lights) = p.preset(name) {
                let lights: Map<String, Value> = lights
                    .into_iter()
                    .map(|(lane, l)| (lane.to_string(), json!(l.as_str())))
                    .collect();
                m.insert(name.into(), Value::Object(lights));
            }
        }
        Value::Object(m)
    });
    let preset_lengths = with_lanes.and_then(|p| {
        let m: Map<String, Value> = p
            .presets
            .0
            .iter()
            .filter_map(|(name, c)| {
                let v = match (&c.until, &c.for_) {
                    (Some(u), _) => json!({ "until": u }),
                    (None, Some(f)) => json!({ "for": f }),
                    (None, None) => return None,
                };
                Some((name.clone(), v))
            })
            .collect();
        (!m.is_empty()).then_some(Value::Object(m))
    });
    let mut r = PolicyShowResult {
        paused,
        levels,
        grants,
        away,
        pause_reason,
        lanes,
        presets,
        preset_lengths,
        grades: crate::grades::bar_wire(&profile),
        hand_back: profile
            .policy
            .as_ref()
            .filter(|_| profile.acked)
            .map(|p| json!({ "parked": p.hand_back.parked.as_str() })),
        pending: lock(&shared.pending).clone(),
        ..PolicyShowResult::default()
    };
    if let Some(k) = p.kind {
        let kind = CommandKind::parse(&k).map_err(ErrorBody::from)?;
        // With `item`: the decision for a command about that item, so the trace names its
        // lane, the light and the grant. An item herd does not know is an error, not the
        // answer for no item: a mistyped id must not read as "in no lane".
        if let Some(item) = p.item.clone() {
            let id = item.clone();
            let known = shared
                .store
                .read(move |v| Ok::<_, herd_store::Error>(v.item(&id)?.is_some()))
                .await
                .map_err(store_error)?;
            if !known {
                return Err(
                    ErrorBody::new(ErrorCode::NotFound, format!("no item {item}"))
                        .detail("item", item),
                );
            }
        }
        let d = exec.level_for(kind, p.item.clone()).await;
        r.class = Some(kind.class().as_str().to_string());
        r.level = d.level.map(|l| l.as_str().to_string());
        r.trace = Some(d.trace);
        r.kind = Some(kind.as_str().to_string());
    }
    Ok(to_value(&r))
}

/// The end of the live away window: the latest end of a live grant of origin `away`.
pub(crate) fn away_until(v: &herd_store::View<'_>, now: i64) -> herd_store::Result<Option<String>> {
    Ok(v.live_grants(now)?
        .iter()
        .filter(|g| g.origin == herd_protocol::GrantOrigin::Away.as_str())
        .map(|g| g.expires_at)
        .max()
        .map(herd_protocol::format_ms))
}

/// The reason of a pause event: `detail` is the reason as a string (older rows may hold an
/// object with `reason`).
fn pause_reason_of(payload: &Value) -> Option<String> {
    let d = payload.get("detail")?;
    d.as_str()
        .or_else(|| d.get("reason").and_then(Value::as_str))
        .filter(|r| !r.trim().is_empty())
        .map(str::to_string)
}

async fn contract_get(
    shared: &Shared,
    caller: &Caller,
    p: ContractGetParams,
) -> Result<Value, ErrorBody> {
    // A role without a session: the contract that role would get now (a preview).
    if p.session.is_none() {
        if let Some(role) = p.role.clone() {
            return contract_preview(shared, &role, p).await;
        }
    }
    let sid = p
        .session
        .clone()
        .or_else(|| caller.session_id().map(str::to_string));
    let Some(sid) = sid else {
        return Err(
            ErrorBody::new(ErrorCode::NotFound, "not a herd session: name a session")
                .detail("session", Value::Null),
        );
    };
    let s2 = sid.clone();
    let row = shared
        .store
        .read(move |v| v.session(&s2))
        .await
        .map_err(store_error)?;
    let Some(row) = row else {
        return Err(
            ErrorBody::new(ErrorCode::NotFound, format!("no session {sid}")).detail("session", sid),
        );
    };
    let text = std::fs::read_to_string(shared.home.contract_file(&sid)).map_err(|_| {
        ErrorBody::new(
            ErrorCode::NotFound,
            format!("session {sid} has no contract file"),
        )
        .detail("session", sid.clone())
    })?;
    Ok(to_value(&ContractGetResult {
        role: row.role.unwrap_or_default(),
        hash: ack::content_hash(text.as_bytes()),
        text,
    }))
}

/// `contract.get` with `role` and no `session`: the contract a session of that role would get
/// if it started now, for the plan and item named, on `harness` or the role's default harness
/// in the approved profile. Rendered as a start renders it (herd-exec's `contract_ctx`), for
/// the placeholder session `preview`; nothing is written.
async fn contract_preview(
    shared: &Shared,
    role: &str,
    p: ContractGetParams,
) -> Result<Value, ErrorBody> {
    use herd_profile::template::{self, ContractCtx};
    let r = herd_protocol::Role::parse(role)
        .map_err(|e| ErrorBody::bad_param("role", e.to_string()))?;
    let profile = shared.profile();
    let Some(pt) = profile.profile.clone() else {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            "no approved profile.toml: herd renders no contract",
        )
        .detail("reason", "profile"));
    };
    let harness = p
        .harness
        .clone()
        .unwrap_or_else(|| pt.roles.get(r).default.clone());
    let Some(manifest) = profile.manifests.get(&harness).cloned() else {
        return Err(ErrorBody::bad_param(
            "harness",
            format!("no harness manifest {harness}"),
        ));
    };
    let (plan, item) = (p.plan.clone(), p.item.clone());
    let plan = plan.or_else(|| {
        item.as_deref()
            .and_then(herd_profile::rights::plan_of_item)
            .map(str::to_string)
    });
    let h2 = harness.clone();
    let ctx = shared
        .store
        .read(move |v| {
            let ctx = ContractCtx::new("preview", &h2, r, "preview");
            contract_ctx(v, ctx, plan.as_deref(), item.as_deref())
        })
        .await
        .map_err(store_error)??;
    let text =
        template::render_contract(&profile.templates, &manifest, &pt, &ctx).map_err(|e| {
            ErrorBody::new(
                ErrorCode::Precondition,
                format!("the {role} contract does not render: {e}"),
            )
            .detail("reason", "render")
        })?;
    Ok(json!({
        "role": r.as_str(),
        "hash": ack::content_hash(text.as_bytes()),
        "text": text,
        "preview": true,
    }))
}

/// The context a contract renders with, as herd-exec's `contract_ctx` builds it for a start:
/// the plan's title and planner, and the item's key, title, done rule, repository, note and
/// branch. A plan or an item that does not exist is `not_found`.
pub(crate) fn contract_ctx(
    v: &herd_store::View<'_>,
    mut ctx: herd_profile::template::ContractCtx,
    plan: Option<&str>,
    item: Option<&str>,
) -> herd_store::Result<Result<herd_profile::template::ContractCtx, ErrorBody>> {
    use herd_profile::template;
    if let Some(pl) = plan {
        let Some(row) = v.plan(pl)? else {
            return Ok(Err(ErrorBody::new(
                ErrorCode::NotFound,
                format!("no plan {pl}"),
            )
            .detail("plan", pl.to_string())));
        };
        ctx.plan = Some(pl.to_string());
        ctx.plan_title = Some(row.title.clone()).filter(|t| !t.is_empty());
        if let Some(ps) = row.planner_session_id {
            if let Some(planner) = v.session(&ps)? {
                ctx.planner_name = planner.name;
                ctx.planner_harness = Some(planner.harness);
            }
        }
    }
    if let Some(i) = item {
        let Some(row) = v.item(i)? else {
            return Ok(Err(ErrorBody::new(
                ErrorCode::NotFound,
                format!("no item {i}"),
            )
            .detail("item", i.to_string())));
        };
        ctx.item = Some(i.to_string());
        ctx.item_key = Some(row.key.clone());
        ctx.item_title = template::title_for_agents(&row.title, &row.key, &row.extra.to_value());
        ctx.done_rule = Some(row.done_rule.as_str().to_string());
        ctx.repo = row.repo.clone();
        ctx.note_path = row.note_path.clone();
        ctx.branch = row.branch.clone();
    }
    Ok(Ok(ctx))
}

async fn session_report(
    shared: &Shared,
    caller: &Caller,
    p: SessionReportParams,
) -> Result<Value, ErrorBody> {
    let Some(s) = caller
        .session
        .clone()
        .filter(|_| caller.actor == ActorKind::Session)
    else {
        return Ok(json!({}));
    };
    if p.harness != s.harness {
        return Ok(json!({}));
    }
    let manifest = shared.profile().manifests.get(&s.harness).cloned();
    let origin = caller.origin();
    match p.event.as_str() {
        "session_start" => {
            let perm = reported_perm(manifest.as_ref(), p.perm.as_deref());
            let sid = s.id.clone();
            // A harness that resumes by path (Pi) reports its session file; it
            // is the row's `harness_session_path` for a later resume.
            let by_path = manifest.as_ref().is_some_and(|m| {
                m.session
                    .resume_args
                    .iter()
                    .any(|a| a.contains("{harness_session_path}"))
            });
            let path = p
                .transcript
                .clone()
                .filter(|t| by_path && t.starts_with('/') && !t.chars().any(char::is_control));
            shared
                .store
                .write(origin, move |tx| {
                    if let Some(hs) = &p.harness_session {
                        tx.report_harness_session(&sid, hs, p.source.as_deref())?;
                    }
                    if let Some(path) = path {
                        let cur = tx.session(&sid)?.and_then(|r| r.harness_session_path);
                        if cur.as_deref() != Some(path.as_str()) {
                            tx.update_session(
                                &sid,
                                SessionPatch {
                                    harness_session_path: Some(Some(path)),
                                    ..SessionPatch::default()
                                },
                                "reported by the session-start hook",
                            )?;
                        }
                    }
                    apply_perm(tx, &sid, perm, "reported by the session-start hook")?;
                    Ok::<(), herd_store::Error>(())
                })
                .await
                .map_err(store_error)?;
        }
        "blocked" => {
            let kind = p
                .blocked_kind
                .as_deref()
                .and_then(|k| BlockedKind::parse(k).ok())
                .unwrap_or(BlockedKind::Permission);
            let text = p.text.clone().or_else(|| p.tool.clone());
            let perm = reported_perm(manifest.as_ref(), p.perm.as_deref());
            let sid = s.id.clone();
            // A question sent with `herd ask` is its own source, which a reply
            // or a wake may pass; everything else a report says (a permission request, the
            // harness's own question tool, the plan dialog) stays `report`.
            let source = if p.source.as_deref() == Some("ask") && kind == BlockedKind::Question {
                IncidentSource::Ask
            } else {
                IncidentSource::Report
            };
            shared
                .store
                .write(origin, move |tx| {
                    apply_perm(tx, &sid, perm, "reported with a permission request")?;
                    tx.set_session_status(
                        &sid,
                        SessionStatus::Blocked,
                        Some(kind),
                        text.as_deref(),
                    )?;
                    let head = tx.now().to_string();
                    tx.open_incident(
                        IncidentKind::SessionBlocked,
                        &format!("session:{sid}"),
                        &head,
                        Subject::session(&sid),
                        source,
                    )?;
                    Ok::<(), herd_store::Error>(())
                })
                .await
                .map_err(store_error)?;
        }
        // herd's Pi extension saw a model call end with stopReason "error", or Claude Code's
        // `StopFailure` hook a usage limit; herdr shows either as a finished turn. The turn is
        // not done: any `session.turn_done` the observer opened for it closes, a
        // `session.turn_failed` opens (it keeps the observer from opening one when herdr's
        // `done` comes later) and the owner gets a `turn_failed` notice with the error, a row
        // of needs_you. A usage limit trips the breaker instead of that notice
        // (`session.usage_limited`, breakers.rs): its card names the error.
        "turn_failed" => {
            let sid = s.id.clone();
            let item = s.item_id.clone();
            let name = s.name.clone().unwrap_or_else(|| s.id.clone());
            let limited = crate::breakers::usage_limit(p.error.as_deref(), p.text.as_deref());
            let error = p.error.clone();
            let text = p
                .text
                .clone()
                .map(|t| t.chars().take(500).collect::<String>())
                .unwrap_or_else(|| "the model call failed".into());
            shared
                .store
                .write(origin, move |tx| {
                    for i in tx.incidents_of(None, Some(&sid))? {
                        if i.closed_at.is_none() && i.kind == IncidentKind::SessionTurnDone.as_str()
                        {
                            tx.close_incident(i.id)?;
                        }
                    }
                    let head = tx.now().to_string();
                    let opened = tx.open_incident(
                        IncidentKind::SessionTurnFailed,
                        &format!("session:{sid}"),
                        &head,
                        Subject::session(&sid),
                        IncidentSource::Report,
                    )?;
                    if limited {
                        let said = match &error {
                            Some(e) => format!("{} reported {e}: {text}", s.harness),
                            None => format!("{} reported: {text}", s.harness),
                        };
                        crate::breakers::trip(
                            tx,
                            crate::breakers::Trip {
                                kind: IncidentKind::SessionUsageLimited,
                                session: Some(&sid),
                                item: item.as_deref(),
                                head: &head,
                                evidence: format!("a usage limit: {said}"),
                            },
                        )?;
                    } else if opened.is_some() {
                        tx.append_event(
                            herd_store::model::EventDraft::new(
                                herd_protocol::EventKind::NoticeRaised,
                            )
                            .subject(Subject::session(&sid))
                            .field("kind", "turn_failed")
                            .field(
                                "text",
                                format!("session {name}: the model call failed: {text}"),
                            ),
                        )?;
                    }
                    Ok::<(), herd_store::Error>(())
                })
                .await
                .map_err(store_error)?;
        }
        // The next run of a session whose turn failed started: the failure is over.
        "turn_start" => {
            let sid = s.id.clone();
            shared
                .store
                .write(origin, move |tx| {
                    for i in tx.incidents_of(None, Some(&sid))? {
                        if i.closed_at.is_none()
                            && i.kind == IncidentKind::SessionTurnFailed.as_str()
                        {
                            tx.close_incident(i.id)?;
                        }
                    }
                    Ok::<(), herd_store::Error>(())
                })
                .await
                .map_err(store_error)?;
        }
        other => {
            return Err(ErrorBody::bad_param(
                "event",
                format!("unknown event {other}: session_start, blocked, turn_failed or turn_start"),
            ))
        }
    }
    Ok(json!({}))
}

/// Pi's built-in tools that only read: in mode `reviewed` herd allows them
/// without asking, when the extension says the tool is Pi's own built-in one.
pub(crate) const PI_READ_ONLY: &[&str] = &["read", "grep", "find", "ls"];

/// `session.gate`: herd's Pi extension asks before every tool call. The answer
/// comes from the stricter of the session's stored permission mode (none stored: `ask`) and
/// the extension's own `--herd-gate` mode: `off` and `unattended` allow, `reviewed` allows
/// Pi's built-in read-only tools and asks for every other, `ask` asks for every tool. A
/// caller that is not a live session herd started, another harness, another harness session
/// or an unknown mode is denied. Never an error for an agent's question: the extension reads
/// only `allow`, `ask` and `deny`, and refuses on anything else.
async fn session_gate(
    shared: &Shared,
    caller: &Caller,
    p: SessionGateParams,
) -> Result<Value, ErrorBody> {
    let deny = |reason: &str| {
        Ok(to_value(&SessionGateResult {
            decision: "deny".into(),
            reason: reason.to_string(),
        }))
    };
    let Some(s) = caller
        .session
        .clone()
        .filter(|_| caller.actor == ActorKind::Session)
    else {
        return deny("not a session herd started");
    };
    if s.state != herd_protocol::SessionState::Live {
        return deny("the session is not live");
    }
    if p.harness != s.harness {
        return deny("another harness than the session's");
    }
    let manifest = shared.profile().manifests.get(&s.harness).cloned();
    if manifest
        .as_ref()
        .is_none_or(|m| m.hooks.dialect != herd_profile::harness::Dialect::PiExtension)
    {
        return deny("the session's harness has no herd gate");
    }
    if let (Some(row), Some(asked)) = (&s.harness_session_id, &p.harness_session) {
        if row != asked {
            return deny("another harness session than the session's");
        }
    }
    let flag = match p.gate.as_str() {
        "ask" => herd_protocol::PermMode::Ask,
        "reviewed" => herd_protocol::PermMode::Reviewed,
        "off" => herd_protocol::PermMode::Unattended,
        _ => return deny("unknown gate mode"),
    };
    let stored = s
        .perm
        .as_deref()
        .and_then(|m| herd_protocol::PermMode::parse(m).ok())
        .unwrap_or(herd_protocol::PermMode::Ask);
    let rank = |m: herd_protocol::PermMode| match m {
        herd_protocol::PermMode::Ask => 0,
        herd_protocol::PermMode::Reviewed => 1,
        herd_protocol::PermMode::Unattended => 2,
    };
    let mode = if rank(flag) <= rank(stored) {
        flag
    } else {
        stored
    };
    let (decision, reason) = match mode {
        herd_protocol::PermMode::Unattended => {
            ("allow", "mode unattended: nothing asks".to_string())
        }
        herd_protocol::PermMode::Reviewed
            if p.builtin && PI_READ_ONLY.contains(&p.tool.as_str()) =>
        {
            ("allow", format!("mode reviewed: {} only reads", p.tool))
        }
        herd_protocol::PermMode::Reviewed => {
            ("ask", format!("mode reviewed: {} asks the owner", p.tool))
        }
        herd_protocol::PermMode::Ask => (
            "ask",
            "mode ask: every tool call asks the owner".to_string(),
        ),
    };
    Ok(to_value(&SessionGateResult {
        decision: decision.into(),
        reason,
    }))
}

/// A permission mode a hook reported: `None` when none was reported, `Some(Ok(mode))`
/// when `[hooks.perm_map]` maps it, `Some(Err(native))` when it does not.
fn reported_perm(
    manifest: Option<&herd_profile::harness::Manifest>,
    native: Option<&str>,
) -> Option<Result<herd_protocol::PermMode, String>> {
    let n = native?;
    Some(
        manifest
            .and_then(|m| m.map_perm(n))
            .ok_or_else(|| n.to_string()),
    )
}

/// harness.md `[hooks.perm_map]`: a mapped mode is stored; an unmapped one stores NULL and
/// raises a notice (herd does not know what the session may do).
fn apply_perm(
    tx: &mut herd_store::Tx<'_>,
    sid: &str,
    perm: Option<Result<herd_protocol::PermMode, String>>,
    why: &str,
) -> herd_store::Result<()> {
    let Some(perm) = perm else {
        return Ok(());
    };
    let value = perm.as_ref().ok().copied();
    let current = tx.session(sid)?.and_then(|s| s.perm);
    if current.as_deref() != value.map(|v| v.as_str()) {
        tx.update_session(
            sid,
            SessionPatch {
                perm: Some(value),
                ..SessionPatch::default()
            },
            why,
        )?;
    }
    if let Err(native) = perm {
        tx.append_event(
            herd_store::model::EventDraft::new(herd_protocol::EventKind::NoticeRaised)
                .subject(Subject::session(sid))
                .field("kind", "perm_unknown")
                .field(
                    "text",
                    format!(
                        "session {sid} runs in permission mode {native}, which the manifest \
                         does not map; its mode is unknown"
                    ),
                ),
        )?;
    }
    Ok(())
}

fn web_open(shared: &Shared) -> Result<Value, ErrorBody> {
    let code = shared.random_hex(16);
    let expires = shared.now() + 60_000;
    lock(&shared.web).codes.insert(code.clone(), expires);
    // The code rides in the fragment, which the browser never sends to a server: the page
    // reads it and spends it with `POST /api/session` (wire.md section 11).
    let url = format!("http://{}/auth#code={code}", shared.web_addr());
    shared.opener.open(&url).map_err(|e| {
        ErrorBody::new(
            ErrorCode::Unavailable,
            format!("cannot open the browser: {e}"),
        )
        .detail("what", "herdd")
    })?;
    Ok(json!({}))
}

/// `web.signout`: every web session ends, in memory and in `state/web-sessions.json`, with
/// every unspent one-time code. An open board tab shows the sign-in wall on its next call.
fn web_signout(shared: &Shared) -> Result<Value, ErrorBody> {
    let mut web = lock(&shared.web);
    let ended = web.sessions.len();
    web.sessions.clear();
    web.codes.clear();
    crate::web_session::save(&shared.home, &web.sessions).map_err(|e| {
        ErrorBody::new(
            ErrorCode::Internal,
            format!(
                "the sign-ins ended until herdd stops, but {} could not be written: {e}",
                crate::web_session::path(&shared.home).display()
            ),
        )
    })?;
    Ok(json!({ "ended": ended }))
}

/// Whether a command kind is one the skeleton runs.
pub(crate) fn in_skeleton(kind: CommandKind) -> bool {
    herd_protocol::kinds::SKELETON_KINDS.contains(&kind)
}

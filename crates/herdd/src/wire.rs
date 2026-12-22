//! Store rows on the wire (wire.md sections 6 and 7), store errors as wire errors, and the
//! derived caller (section 5).

use herd_protocol::types::{WireActor, WireCommand, WireEvent, WireItem, WireSession, WireSubject};
use herd_protocol::{format_ms, ActorKind, Channel, CommandKind, ErrorBody, ErrorCode, Role};
use herd_store::model::{Command, Event, Item, Origin, Session};
use serde_json::Value;

/// Who is calling, as herdd derived it.
#[derive(Clone, Debug)]
pub(crate) struct Caller {
    pub(crate) actor: ActorKind,
    pub(crate) channel: Channel,
    pub(crate) session: Option<Session>,
    pub(crate) ctx_mismatch: bool,
    /// The rule id, for actor `rule` (channel `rule`): a rule of the acknowledged
    /// `rules.toml` that fired (profile.md section 6, C3).
    pub(crate) rule: Option<String>,
    /// The `rule.exec` command whose program made this call (its `HERD_RULE_RUN` token):
    /// the cause of what the call files, so no rule fires on it (C5).
    pub(crate) cause: Option<String>,
    /// The herdr pane a socket caller named in its context (`HERDR_PANE_ID`). `herd
    /// register` from the pane of an agent herd did not start files its adoption with it.
    pub(crate) pane: Option<String>,
}

impl Caller {
    pub(crate) fn owner() -> Caller {
        Caller {
            actor: ActorKind::Owner,
            channel: Channel::Web,
            session: None,
            ctx_mismatch: false,
            rule: None,
            cause: None,
            pane: None,
        }
    }

    /// A rule of the acknowledged `rules.toml` (actor `rule`, channel `rule`).
    pub(crate) fn rule(id: &str) -> Caller {
        Caller {
            actor: ActorKind::Rule,
            channel: Channel::Rule,
            session: None,
            ctx_mismatch: false,
            rule: Some(id.to_string()),
            cause: None,
            pane: None,
        }
    }

    /// herd's supervisor on shift (actor `supervisor`, channel `internal`): what it files
    /// goes through the same checks as anyone's (profile.md section 6, "The supervisor").
    pub(crate) fn supervisor() -> Caller {
        Caller {
            actor: ActorKind::Supervisor,
            channel: Channel::Internal,
            session: None,
            ctx_mismatch: false,
            rule: None,
            cause: None,
            pane: None,
        }
    }

    pub(crate) fn origin(&self) -> Origin {
        let o = match (self.actor, &self.session) {
            (ActorKind::Owner, _) => Origin::owner(),
            (ActorKind::Supervisor, _) => Origin::supervisor(),
            (ActorKind::Rule, _) => Origin::rule(self.rule.clone().unwrap_or_default()),
            (ActorKind::Session, Some(s)) => Origin::session(s.id.clone(), self.channel),
            (ActorKind::Herdd, _) => Origin::herdd(),
            _ => Origin::local(self.channel),
        };
        match &self.cause {
            Some(c) => o.caused_by(c.clone()),
            None => o,
        }
    }

    pub(crate) fn session_id(&self) -> Option<&str> {
        match self.actor {
            ActorKind::Session => self.session.as_ref().map(|s| s.id.as_str()),
            _ => None,
        }
    }

    pub(crate) fn role(&self) -> Option<Role> {
        if self.actor != ActorKind::Session {
            return None;
        }
        self.session
            .as_ref()
            .and_then(|s| s.role.as_deref())
            .and_then(|r| Role::parse(r).ok())
    }

    pub(crate) fn owner_web(&self) -> bool {
        self.actor == ActorKind::Owner && self.channel == Channel::Web
    }

    pub(crate) fn wire_actor(&self) -> WireActor {
        let id = match self.actor {
            ActorKind::Rule => self.rule.as_deref().unwrap_or(""),
            _ => self.session_id().unwrap_or(""),
        };
        WireActor {
            kind: self.actor.as_str().to_string(),
            id: id.to_string(),
        }
    }
}

pub(crate) fn store_error(e: herd_store::Error) -> ErrorBody {
    match e {
        herd_store::Error::Invalid { what, value } => {
            ErrorBody::new(ErrorCode::BadRequest, format!("invalid {what}: {value}"))
                .detail("param", what)
        }
        herd_store::Error::NotFound { what, key } => {
            ErrorBody::new(ErrorCode::NotFound, format!("no {what} {key}")).detail(what, key)
        }
        herd_store::Error::Precondition { reason, message } => {
            ErrorBody::new(ErrorCode::Precondition, message).detail("reason", reason)
        }
        herd_store::Error::IdConflict { id } => ErrorBody::new(
            ErrorCode::IdConflict,
            format!("command {id} exists with other params"),
        ),
        herd_store::Error::Gap(g) => ErrorBody::new(
            ErrorCode::Gap,
            match g.reason {
                herd_store::GapReason::EpochChanged => "cursor is from another epoch".to_string(),
                herd_store::GapReason::Pruned => "events after the cursor were pruned".to_string(),
                herd_store::GapReason::Ahead => "cursor is past the head".to_string(),
            },
        )
        .detail("reason", g.reason.as_str())
        .detail("oldest", g.oldest.to_string())
        .detail("head", g.head.to_string())
        .next("herd board --json"),
        herd_store::Error::Closed => {
            ErrorBody::new(ErrorCode::Unavailable, "herdd is stopping").detail("what", "herdd")
        }
        other => ErrorBody::new(ErrorCode::Internal, other.to_string()),
    }
}

pub(crate) fn event(e: &Event, epoch: &str, profile: &str) -> WireEvent {
    WireEvent {
        id: e.id(),
        cursor: format!("{epoch}:{}", e.seq),
        ts: format_ms(e.ts),
        profile: profile.to_string(),
        kind: e.kind.clone(),
        actor: WireActor {
            kind: e.actor_kind.clone(),
            id: e.actor_id.clone(),
        },
        channel: e.channel.clone(),
        cause: e.cause.clone(),
        subject: WireSubject {
            plan: e.plan_id.clone(),
            item: e.item_id.clone(),
            session: e.session_id.clone(),
        },
        payload: e.payload.to_value(),
    }
}

pub(crate) fn command(c: &Command) -> WireCommand {
    WireCommand {
        id: c.id.clone(),
        kind: c.kind.clone(),
        class: CommandKind::parse(&c.kind)
            .map(|k| k.class().as_str().to_string())
            .unwrap_or_default(),
        params: c.params.to_value(),
        actor: WireActor {
            kind: c.actor_kind.clone(),
            id: c.actor_id.clone(),
        },
        channel: c.channel.clone(),
        cause: c.cause.clone(),
        status: c.status.as_str().to_string(),
        level: c.level.clone(),
        reason: c.reason.clone(),
        approved_by: c.approved_by.clone(),
        rendered: c.rendered.clone(),
        created_at: format_ms(c.created_at),
        expires_at: c.expires_at.map(format_ms),
        result: c.result.as_ref().map(|r| r.to_value()),
        trace: None,
    }
}

pub(crate) fn session(s: &Session) -> WireSession {
    WireSession {
        id: s.id.clone(),
        harness: s.harness.clone(),
        harness_session: s.harness_session_id.clone(),
        role: s.role.clone(),
        name: s.name.clone(),
        plan: s.plan_id.clone(),
        item: s.item_id.clone(),
        state: Some(s.state.as_str().to_string()),
        status: Some(s.status.as_str().to_string()),
        blocked_kind: s.blocked_kind.map(|k| k.as_str().to_string()),
        pane: s.pane_id.clone(),
        where_: None,
        perm: s.perm.clone(),
        contract_via: s.contract_via.clone(),
        resume: None,
        ..WireSession::default()
    }
}

/// A session with every fact the board shows (`sessions.list`): the row's times, model,
/// blocked text and composer flag, plus what herdd adds from elsewhere: `restored` (the
/// binding names an agent herd did not start), `where` (labels from herdr's layout) and
/// `resume` (from the manifest).
pub(crate) fn session_full(
    s: &Session,
    restored: bool,
    has_news: bool,
    where_: Option<String>,
    resume: Option<Vec<String>>,
) -> WireSession {
    WireSession {
        blocked_text: s.blocked_text.clone(),
        status_at: s.status_at.map(format_ms),
        created_at: Some(format_ms(s.created_at)),
        last_milestone_at: s.last_milestone_at.map(format_ms),
        model: s.model.clone(),
        composer_dirty: s.composer_dirty,
        restored,
        has_news,
        where_,
        resume,
        ..session(s)
    }
}

pub(crate) fn item(
    i: &Item,
    deps: Vec<String>,
    startable: bool,
    session: Option<String>,
) -> WireItem {
    WireItem {
        id: i.id.clone(),
        plan: i.plan_id.clone(),
        key: i.key.clone(),
        title: i.title.clone(),
        done_rule: i.done_rule.as_str().to_string(),
        state: i.state.as_str().to_string(),
        repo: i.repo.clone(),
        ticket: i.ticket.clone(),
        branch: i.branch.clone(),
        pr: i.pr_number,
        // Filled by the caller from the facts (`View::item_head`).
        head_sha: None,
        land_sha: i.land_sha.clone(),
        verdict: i.verdict.map(|v| v.as_str().to_string()),
        depends_on: deps,
        startable,
        note_path: i.note_path.clone(),
        session,
        updated_at: format_ms(i.updated_at),
        lane: None,
    }
}

pub(crate) fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}
